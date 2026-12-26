//! FFI bridge for `transform_log_gc.c` (`part_blocks`, `verify`, `prune`, `move_event`).

use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::xform_ops::{RootDirData, compute_prune_plan};
use sift_f2_compact::xform_wire::OutIdxEntry;
use sift_f2_wire::tags::SiftSectionTag;
use sift_f2_wire::transform_log::SiftTransformDirEntry;
use sift_host::SiftError;

use crate::c_host::sift_host_check_interrupts;
use crate::f2d_storage_ffi::abi::{
    CExtent, INVALID_BLOCK_NUMBER, pg_alloc, pg_free, sift_f2d_fsm_release_try,
    sift_f2d_part_section,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftPart, CSiftTransformEventView};
use crate::f2d_storage_ffi::compact_core_ffi::pg_try::{pg_try, pg_try_void};
use crate::f2d_storage_ffi::compact_core_ffi::xform_log_api::{
    find_lineage_ref_try, note_root_read, open_part_try, parse_root_bytes_try, part_blocks_raw_try,
    rcache_install_or_invalidate, rcache_lookup_part_try, read_meta_dir_try, read_root_try,
    read_sec_raw_try, sift_transform_root_free, with_scratch_mcxt,
};
use crate::f2d_storage_ffi::pg_prims::VacReadGuard;
use crate::f2d_storage_ffi::xform_batch_ffi::{
    sift_rs_xform_read_event_full, sift_transform_event_free,
};
use crate::f2d_storage_ffi::xform_log_ffi::{CSiftU64SetPrefix, write_root_merged_inner};
use crate::f2d_storage_ffi::xform_ops_ffi::{
    c_dir_to_rust, c_out_to_rust, pg_dup_slice, read_xform_event_via_c, rust_dir_to_c,
    rust_out_to_c,
};
use crate::f2d_storage_ffi::xform_root_cache_ffi::{
    CSiftManifestScopeRef, CSiftTransformDirEntry, CSiftTransformOutEntry, CSiftTransformRootView,
};
use crate::f2d_storage_ffi::{err_from_buf, invalid_err, oom_err};
use crate::ffi_guard;
use crate::guard::opt_slice;

const SEC_TRANSFORM_EVENT: u16 = SiftSectionTag::SecTransformEvent as u16;
use crate::f2::storage::abi::consts::SIFT_SCOPE_LINEAGE_ORD;

/// C-ABI mirror of `SiftPartMove` (`src/col/f2/part/format.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CSiftPartMove {
    header_blk: u32,
    _pad0: u32,
    made: *mut CExtent,
    nmade: c_int,
    _pad1: c_int,
    freed: *mut CExtent,
    nfreed: c_int,
    _pad2: c_int,
}

const _: () = assert!(core::mem::size_of::<CSiftPartMove>() == 40);

#[inline]
unsafe fn sift_part_move_tail(
    rel: *mut c_void,
    part: *const CSiftPart,
    cut: u32,
    to: *const CExtent,
    nto: c_int,
) -> CSiftPartMove {
    // SAFETY: forwards to canonical `f2_part_ffi::api::sift_part_move_tail`.
    let r = unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_move_tail(
            rel,
            part.cast(),
            cut,
            to.cast(),
            nto,
        )
    };
    CSiftPartMove {
        header_blk: r.header_blk,
        _pad0: r._pad0,
        made: r.made.cast(),
        nmade: r.nmade,
        _pad1: r._pad1 as c_int,
        freed: r.freed.cast(),
        nfreed: r.nfreed,
        _pad2: r._pad2 as c_int,
    }
}

#[inline]
unsafe fn sift_f2s_commit_lineage_cas(
    rel: *mut c_void,
    new_ref: *mut CSiftManifestScopeRef,
    old_ref: *const CSiftManifestScopeRef,
    rel_ext: *mut CExtent,
    nrel: c_int,
) {
    unsafe {
        crate::f2::scope::store::lineage_api::sift_f2s_commit_lineage_cas(
            rel,
            new_ref,
            old_ref,
            rel_ext.cast(),
            nrel,
        )
    };
}

use crate::f2::storage::compat::f2d_storage_ffi::compact_core_ffi::pg_leaves::sift_f2c_manifest_commit_scope;

fn free_raw_opt(p: *mut u8) {
    if !p.is_null() {
        // SAFETY: frees PG-allocated raw buffer.
        unsafe { pg_free(p.cast()) };
    }
}

unsafe fn parse_raw_or_free(
    raw: *mut c_void,
    len: u64,
    rv: *mut CSiftTransformRootView,
) -> Result<bool, SiftError> {
    // SAFETY: parses root bytes without throwing, freeing `raw` unless adopted into `rv`.
    match unsafe { parse_root_bytes_try(raw, len, rv) } {
        Ok(true) => Ok(true),
        Ok(false) => {
            free_raw_opt(raw.cast());
            Ok(false)
        }
        Err(e) => {
            free_raw_opt(raw.cast());
            Err(e)
        }
    }
}

unsafe fn read_part_root_view_try(
    rel: *mut c_void,
    part: *const CSiftPart,
    rv: *mut CSiftTransformRootView,
) -> Result<bool, SiftError> {
    if part.is_null() {
        return Ok(false);
    }
    // SAFETY: checks if `SEC_TRANSFORM_EVENT` exists in `part`.
    if unsafe { sift_f2d_part_section(part.cast(), SEC_TRANSFORM_EVENT) }.is_null() {
        return Ok(false);
    }
    // SAFETY: `part` non-null.
    let (hblk, pgen) = unsafe { ((*part).header_blk, (*part).hdr.part_gen) };
    // SAFETY: non-throwing cache lookup.
    if unsafe { rcache_lookup_part_try(rel, hblk, pgen, rv)? } {
        return Ok(true);
    }
    let (raw, len) = read_sec_raw_try(rel, part.cast(), SEC_TRANSFORM_EVENT)?;
    note_root_read();
    if raw.is_null() {
        return Ok(false);
    }
    // SAFETY: parses or frees `raw`.
    unsafe { parse_raw_or_free(raw, len, rv) }
}

fn part_blocks_vec(part: *const CSiftPart) -> Result<Vec<CExtent>, SiftError> {
    let (ptr_ext, n) = part_blocks_raw_try(part.cast())?;
    if n <= 0 || ptr_ext.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: `ptr_ext` holds `n` `CExtent` entries.
    let v = unsafe { opt_slice(ptr_ext, n as usize) }.to_vec();
    // SAFETY: frees temporary PG allocation.
    unsafe { pg_free(ptr_ext.cast()) };
    Ok(v)
}

fn part_blocks_inner(
    rel: *mut c_void,
    part: *const CSiftPart,
    keep: *const CSiftPart,
) -> Result<Option<Vec<CExtent>>, SiftError> {
    // SAFETY: POD zero-init.
    let mut rv: CSiftTransformRootView = unsafe { zeroed() };
    // SAFETY: reads `part` root view.
    if !unsafe { read_part_root_view_try(rel, part, &mut rv)? } {
        return Ok(None);
    }
    // SAFETY: POD zero-init.
    let mut krv: CSiftTransformRootView = unsafe { zeroed() };
    // SAFETY: reads optional `keep` root view.
    if let Err(e) = unsafe { read_part_root_view_try(rel, keep, &mut krv) } {
        // SAFETY: releases `rv` on error.
        unsafe { sift_transform_root_free(&mut rv) };
        return Err(e);
    }
    // SAFETY: `rv.dir` and `krv.dir` hold declared counts.
    let rdir = unsafe { opt_slice(rv.dir, rv.dir_hdr.ndir as usize) };
    // SAFETY: `krv.dir` holds `krv.dir_hdr.ndir` entries.
    let kdir = unsafe { opt_slice(krv.dir, krv.dir_hdr.ndir as usize) };
    let diff: Vec<CSiftTransformDirEntry> = rdir
        .iter()
        .copied()
        .filter(|e| !kdir.iter().any(|k| k.event_gen == e.event_gen))
        .collect();
    // SAFETY: frees both root views before collecting extents.
    unsafe {
        sift_transform_root_free(&mut krv);
        sift_transform_root_free(&mut rv);
    }
    let mut all_ext = part_blocks_vec(part)?;
    for de in &diff {
        let ex = with_scratch_mcxt(c"sift transform blocks".as_ptr(), |_| {
            let ep = open_part_try(rel, de.header_blk, de.event_gen)?;
            part_blocks_vec(ep.cast())
        })?;
        all_ext.extend_from_slice(&ex);
    }
    Ok(Some(all_ext))
}

/// Replaces `sift_transform_part_blocks` (`transform_log_gc.c`).
///
/// # Safety
/// `part` may be null; `out_ext` and `out_n` writable.
pub(crate) unsafe extern "C" fn sift_rs_xform_part_blocks_full(
    rel: *mut c_void,
    part: *const CSiftPart,
    keep: *const CSiftPart,
    out_ext: *mut *mut CExtent,
    out_n: *mut c_int,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_ext.is_null() || out_n.is_null() || ok_out.is_null() {
            return Err(invalid_err("null part_blocks_full arg"));
        }
        // SAFETY: `ok_out` non-null.
        unsafe { *ok_out = false };
        let Some(all_ext) = part_blocks_inner(rel, part, keep)? else {
            return Ok(());
        };
        let ext_ptr = if all_ext.is_empty() {
            ptr::null_mut()
        } else {
            // SAFETY: duplicates `all_ext` into PG MemoryContext.
            unsafe { pg_dup_slice(&all_ext)? }
        };
        // SAFETY: outputs validated non-null.
        unsafe {
            *out_ext = ext_ptr;
            *out_n = all_ext.len() as c_int;
            *ok_out = true;
        }
        Ok(())
    })
}

/// Replaces `sift_transform_verify` (`transform_log_gc.c`).
///
/// # Safety
/// `root_part` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_xform_verify_full(
    rel: *mut c_void,
    root_part: *const CSiftPart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if root_part.is_null() {
            return Ok(());
        }
        // SAFETY: checks for `SEC_TRANSFORM_EVENT`.
        if unsafe { sift_f2d_part_section(root_part.cast(), SEC_TRANSFORM_EVENT) }.is_null() {
            return Ok(());
        }
        let (raw, len) = read_sec_raw_try(rel, root_part.cast(), SEC_TRANSFORM_EVENT)?;
        if raw.is_null() {
            return Ok(());
        }
        // SAFETY: POD zero-init.
        let mut rv: CSiftTransformRootView = unsafe { zeroed() };
        // SAFETY: parses root bytes or frees `raw`.
        if !unsafe { parse_raw_or_free(raw, len, &mut rv)? } {
            return Ok(());
        }
        // SAFETY: `rv.dir` holds `rv.dir_hdr.ndir` entries.
        let dir = unsafe { opt_slice(rv.dir, rv.dir_hdr.ndir as usize) };
        let res = (|| -> Result<(), SiftError> {
            for de in dir {
                let mut ieb = SiftErrBuf::default();
                // SAFETY: checks PG interrupts.
                let st = unsafe { sift_host_check_interrupts(&mut ieb) };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ieb));
                }
                // SAFETY: POD zero-init.
                let mut ev: CSiftTransformEventView = unsafe { zeroed() };
                let mut ok = false;
                // SAFETY: direct Rust call to `sift_rs_xform_read_event_full`.
                let st = unsafe {
                    sift_rs_xform_read_event_full(rel, de, true, &mut ev, &mut ok, &mut ieb)
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ieb));
                }
                if ok {
                    // SAFETY: frees event view.
                    unsafe { sift_transform_event_free(&mut ev) };
                }
            }
            Ok(())
        })();
        // SAFETY: frees root view unconditionally.
        unsafe { sift_transform_root_free(&mut rv) };
        res
    })
}

/// Replaces `sift_transform_prune` + `collect_u64set_keys` (`transform_log_gc.c`).
///
/// # Safety
/// `named` may be null.
pub(crate) unsafe extern "C" fn sift_rs_xform_prune_full(
    rel: *mut c_void,
    named: *const CSiftU64SetPrefix,
    min_preagg_version: u64,
    min_corr_ack_seq: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut meta_buf = [0u8; 512];
        let _ = read_meta_dir_try(rel, &mut meta_buf)?;
        // SAFETY: POD zero-init.
        let mut rv: CSiftTransformRootView = unsafe { zeroed() };
        // SAFETY: reads transform root view without throwing.
        if !unsafe { read_root_try(rel, &mut rv)? } || rv.dir_hdr.ndir == 0 {
            // SAFETY: releases root view.
            unsafe { sift_transform_root_free(&mut rv) };
            return Ok(());
        }
        let res = (|| -> Result<(), SiftError> {
            let Some(old_ref) = find_lineage_ref_try(rel, meta_buf.as_ptr())? else {
                return Ok(());
            };
            let mut named_keys = Vec::new();
            if !named.is_null() {
                // SAFETY: `named` points to valid `SiftU64Set`.
                let ns = unsafe { &*named };
                if ns.n > 0 && !ns.used.is_null() && !ns.key.is_null() {
                    let slots = (ns.mask as usize).saturating_add(1);
                    // SAFETY: `used` holds `(slots + 63) / 64` words; `key` holds `slots` u64s.
                    let used = unsafe { opt_slice(ns.used, slots.div_ceil(64)) };
                    // SAFETY: `key` holds `slots` u64s.
                    let keys = unsafe { opt_slice(ns.key, slots) };
                    named_keys.reserve(ns.n as usize);
                    for (i, &k) in keys.iter().enumerate() {
                        if ((used[i >> 6] >> (i & 63)) & 1) != 0 {
                            named_keys.push(k);
                        }
                    }
                }
            }
            // SAFETY: `rv.dir` holds `rv.dir_hdr.ndir` entries.
            let rdir: Vec<SiftTransformDirEntry> =
                unsafe { opt_slice(rv.dir, rv.dir_hdr.ndir as usize) }
                    .iter()
                    .map(c_dir_to_rust)
                    .collect();
            // SAFETY: `rv.out_idx` holds `rv.dir_hdr.nout_idx` entries.
            let rout: Vec<OutIdxEntry> =
                unsafe { opt_slice(rv.out_idx, rv.dir_hdr.nout_idx as usize) }
                    .iter()
                    .map(c_out_to_rust)
                    .collect();
            let root_data = RootDirData {
                next_seq: rv.root.next_seq,
                retired_seq: rv.dir_hdr.retired_seq,
                dir: rdir,
                out_idx: rout,
            };
            let plan = compute_prune_plan(
                &root_data,
                &named_keys,
                min_preagg_version,
                min_corr_ack_seq,
                |de| read_xform_event_via_c(rel, de, false),
            )?;
            if plan.changed {
                let kdir: Vec<CSiftTransformDirEntry> =
                    plan.kept_dir.iter().map(rust_dir_to_c).collect();
                let kout: Vec<CSiftTransformOutEntry> =
                    plan.kept_out_idx.iter().map(rust_out_to_c).collect();
                let (new_ref, new_raw, new_raw_len) = if !kdir.is_empty() {
                    write_root_merged_inner(
                        rel,
                        rv.root.next_seq,
                        plan.retired_seq,
                        &kdir,
                        &[],
                        &kout,
                        &[],
                        true,
                    )?
                } else {
                    (
                        CSiftManifestScopeRef {
                            scope_ord: SIFT_SCOPE_LINEAGE_ORD,
                            flags: 0,
                            pad: 0,
                            header_blk: INVALID_BLOCK_NUMBER,
                            meta_gen: 0,
                        },
                        ptr::null_mut(),
                        0,
                    )
                };
                let cas_res = (|| -> Result<(), SiftError> {
                    let old_part = open_part_try(rel, old_ref.header_blk, old_ref.meta_gen)?;
                    let new_part = if !kdir.is_empty() {
                        open_part_try(rel, new_ref.header_blk, new_ref.meta_gen)?
                    } else {
                        ptr::null_mut()
                    };
                    let mut rel_ext = part_blocks_inner(rel, old_part.cast(), new_part.cast())?
                        .unwrap_or_default();
                    let mut nr_mut = new_ref;
                    let nr_p = &raw mut nr_mut;
                    let or_p = &raw const old_ref;
                    let re_p = if rel_ext.is_empty() {
                        ptr::null_mut()
                    } else {
                        rel_ext.as_mut_ptr()
                    };
                    let nrel = rel_ext.len() as c_int;
                    // SAFETY: commits lineage CAS under `pg_try`.
                    unsafe {
                        pg_try_void(move || {
                            sift_f2s_commit_lineage_cas(rel, nr_p, or_p, re_p, nrel);
                        })
                    }
                })();
                if let Err(e) = cas_res {
                    free_raw_opt(new_raw);
                    return Err(e);
                }
                rcache_install_or_invalidate(rel, &new_ref, new_raw, new_raw_len);
            }
            Ok(())
        })();
        // SAFETY: always releases `rv`.
        unsafe { sift_transform_root_free(&mut rv) };
        res
    })
}

/// Replaces `sift_transform_move_event` (`transform_log_gc.c`).
///
/// # Safety
/// `to` holds `nto` extents; `applied_out` writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_xform_move_event_full(
    rel: *mut c_void,
    slot: u32,
    gen_val: u64,
    header: u32,
    cut: u32,
    to: *const CExtent,
    nto: c_int,
    applied_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if applied_out.is_null() {
            return Err(invalid_err("null applied_out"));
        }
        // SAFETY: `applied_out` non-null.
        unsafe { *applied_out = false };

        let mut moved = false;
        // SAFETY: POD zero-init.
        let mut old_ref: CSiftManifestScopeRef = unsafe { zeroed() };
        // SAFETY: POD zero-init.
        let mut new_ref: CSiftManifestScopeRef = unsafe { zeroed() };
        // SAFETY: POD zero-init.
        let mut mv: CSiftPartMove = unsafe { zeroed() };
        let mut old_root_ext: Vec<CExtent> = Vec::new();
        let mut new_root_ext: Vec<CExtent> = Vec::new();
        let mut new_raw: *mut u8 = ptr::null_mut();
        let mut new_raw_len = 0u64;
        let mut eb = SiftErrBuf::default();

        {
            // SAFETY: RAII `VacReadGuard` ends vacuum read on scope exit or error.
            let _vac = unsafe { VacReadGuard::begin(rel)? };
            let mut meta_buf = [0u8; 512];
            let _ = read_meta_dir_try(rel, &mut meta_buf)?;
            if let Some(oref) = find_lineage_ref_try(rel, meta_buf.as_ptr())? {
                old_ref = oref;
                let rp = open_part_try(rel, old_ref.header_blk, old_ref.meta_gen)?;
                // SAFETY: POD zero-init.
                let mut rv: CSiftTransformRootView = unsafe { zeroed() };
                // SAFETY: reads root part view.
                if unsafe { read_part_root_view_try(rel, rp.cast(), &mut rv)? } {
                    let move_res = (|| -> Result<(), SiftError> {
                        if slot < rv.dir_hdr.ndir {
                            // SAFETY: `slot < rv.dir_hdr.ndir`.
                            let de = unsafe { *rv.dir.add(slot as usize) };
                            if de.event_gen == gen_val && de.header_blk == header {
                                let ep = open_part_try(rel, header, gen_val)?;
                                // SAFETY: `ep` non-null.
                                let epr = unsafe { &*ep.cast::<CSiftPart>() };
                                if !epr.is_packed && epr.remote.is_null() {
                                    // SAFETY: `rv.dir` holds `rv.dir_hdr.ndir` entries.
                                    let mut dc =
                                        unsafe { opt_slice(rv.dir, rv.dir_hdr.ndir as usize) }
                                            .to_vec();
                                    // SAFETY: `rv.out_idx` holds `rv.dir_hdr.nout_idx` entries.
                                    let rout = unsafe {
                                        opt_slice(rv.out_idx, rv.dir_hdr.nout_idx as usize)
                                    };
                                    old_root_ext = part_blocks_vec(rp.cast())?;
                                    // SAFETY: moves event part tail under `pg_try`.
                                    mv = unsafe {
                                        pg_try(move || {
                                            sift_part_move_tail(rel, ep.cast(), cut, to, nto)
                                        })?
                                    };
                                    dc[slot as usize].header_blk = mv.header_blk;
                                    let (nr, nraw, nlen) = write_root_merged_inner(
                                        rel,
                                        rv.root.next_seq,
                                        rv.dir_hdr.retired_seq,
                                        &dc,
                                        &[],
                                        rout,
                                        &[],
                                        true,
                                    )?;
                                    new_ref = nr;
                                    new_raw = nraw;
                                    new_raw_len = nlen;
                                    let nrp =
                                        open_part_try(rel, new_ref.header_blk, new_ref.meta_gen)?;
                                    new_root_ext = part_blocks_vec(nrp.cast())?;
                                    moved = true;
                                }
                            }
                        }
                        Ok(())
                    })();
                    // SAFETY: always releases `rv`.
                    unsafe { sift_transform_root_free(&mut rv) };
                    move_res?;
                }
            }
        }

        if !moved {
            if nto > 0 {
                // SAFETY: releases unused destination extents.
                let st = unsafe { sift_f2d_fsm_release_try(rel, to, nto, &mut eb) };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
            }
            return Ok(());
        }

        let n0 = mv.nfreed.max(0) as usize;
        let n1 = old_root_ext.len();
        let n_rel = n0 + n1;
        let rel_ext = if n_rel > 0 {
            // SAFETY: allocates combined release extent array.
            let p = unsafe {
                pg_alloc(
                    ptr::null_mut(),
                    n_rel * core::mem::size_of::<CExtent>(),
                    false,
                )
            }
            .cast::<CExtent>();
            if p.is_null() {
                free_raw_opt(new_raw);
                return Err(oom_err());
            }
            // SAFETY: copies freed + old_root extents into `p`.
            unsafe {
                if n0 > 0 && !mv.freed.is_null() {
                    ptr::copy_nonoverlapping(mv.freed, p, n0);
                }
                if n1 > 0 {
                    ptr::copy_nonoverlapping(old_root_ext.as_ptr(), p.add(n0), n1);
                }
            }
            p
        } else {
            ptr::null_mut()
        };

        let nr_p = &raw const new_ref;
        let or_p = &raw const old_ref;
        let nrel_i = n_rel as c_int;
        // SAFETY: commits scope directory CAS under `pg_try`.
        let commit_res = unsafe {
            pg_try(move || sift_f2c_manifest_commit_scope(rel, nr_p, or_p, rel_ext, nrel_i))
        };
        if !rel_ext.is_null() {
            // SAFETY: frees temporary release extent array.
            unsafe { pg_free(rel_ext.cast()) };
        }
        let applied = match commit_res {
            Ok(a) => a,
            Err(e) => {
                free_raw_opt(new_raw);
                return Err(e);
            }
        };
        if !applied {
            if mv.nmade > 0 && !mv.made.is_null() {
                // SAFETY: releases aborted move extents.
                let _ = unsafe { sift_f2d_fsm_release_try(rel, mv.made, mv.nmade, &mut eb) };
            }
            if !new_root_ext.is_empty() {
                // SAFETY: releases aborted new root extents.
                let _ = unsafe {
                    sift_f2d_fsm_release_try(
                        rel,
                        new_root_ext.as_ptr(),
                        new_root_ext.len() as c_int,
                        &mut eb,
                    )
                };
            }
            free_raw_opt(new_raw);
        } else {
            rcache_install_or_invalidate(rel, &new_ref, new_raw, new_raw_len);
        }
        // SAFETY: `applied_out` non-null.
        unsafe { *applied_out = applied };
        Ok(())
    })
}
