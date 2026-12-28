use crate::c::sift_host_check_interrupts;
use crate::f2::consts::SEC_TRANSFORM_EVENT;
use crate::f2::storage::abi::base::{
    CExtent, INVALID_BLOCK_NUMBER, pg_alloc, pg_free, sift_f2d_fsm_release_try,
    sift_f2d_part_section,
};
use crate::f2::storage::abi::consts::SIFT_SCOPE_LINEAGE_ORD;
use crate::f2::storage::abi::structs::{CSiftPart, CSiftTransformEventView};
use crate::f2::storage::common::{invalid_err, oom_err};
use crate::f2::storage::compact::runner::pg_try::{pg_try, pg_try_void};
use crate::f2::storage::compact::runner::xform_log_api::{
    find_lineage_ref_try, note_root_read, open_part_try, parse_root_bytes_try, part_blocks_raw_try,
    rcache_install_or_invalidate, rcache_lookup_part_try, read_meta_dir_try, read_root_try,
    read_sec_raw_try, sift_transform_root_free, with_scratch_mcxt,
};
use crate::f2::storage::compact::xform::batch::{
    sift_rs_xform_read_event_full, sift_transform_event_free,
};
use crate::f2::storage::compact::xform::log::{
    CSiftU64SetPrefix, WriteRootMergedInnerArgs, write_root_merged_inner,
};
use crate::f2::storage::compact::xform::ops::{
    c_dir_to_rust, c_out_to_rust, pg_dup_slice, read_xform_event_via_c, rust_dir_to_c,
    rust_out_to_c,
};
use crate::f2::storage::compact::xform::root_cache::{
    CSiftManifestScopeRef, CSiftTransformDirEntry, CSiftTransformOutEntry, CSiftTransformRootView,
};
/// C-ABI mirror of `SiftPartMove` (`src/col/f2/meta.h`, 40 bytes).
use crate::f2::storage::part::base::format_abi::CPartMove as CSiftPartMove;
use crate::f2::storage::root::pg_prims::VacReadGuard;
use crate::guard::opt_slice;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_compact::xform::{RootDirData, compute_prune_plan};
use sift_f2_compact::xform_wire::OutIdxEntry;
use sift_f2_wire::transform_log::SiftTransformDirEntry;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
const _: () = assert!(core::mem::size_of::<CSiftPartMove>() == 40);
#[inline]
unsafe fn sift_part_move_tail(
    rel: *mut HostRel,
    part: *const CSiftPart,
    cut: u32,
    to: *const CExtent,
    nto: c_int,
) -> CSiftPartMove {
    let r = unsafe {
        crate::f2::storage::part::base::api::sift_part_move_tail(rel, part, cut, to, nto)
    };
    CSiftPartMove {
        header_blk: r.header_blk,
        _pad0: r._pad0,
        made: r.made,
        nmade: r.nmade,
        _pad1: r._pad1,
        freed: r.freed,
        nfreed: r.nfreed,
        _pad2: r._pad2,
    }
}
#[inline]
unsafe fn sift_f2s_commit_lineage_cas(
    rel: *mut HostRel,
    new_ref: *mut CSiftManifestScopeRef,
    old_ref: *const CSiftManifestScopeRef,
    rel_ext: *mut CExtent,
    nrel: c_int,
) {
    unsafe {
        crate::host::sift_f2s_commit_lineage_cas(rel, new_ref, old_ref, rel_ext.cast(), nrel)
    };
}
use crate::f2::storage::compact::runner::pg_leaves::sift_f2c_manifest_commit_scope;
fn free_raw_opt(p: *mut u8) {
    if !p.is_null() {
        unsafe { pg_free(p) };
    }
}
unsafe fn parse_raw_or_free(
    raw: *mut c_void,
    len: u64,
    rv: *mut CSiftTransformRootView,
) -> Result<bool, SiftError> {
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
    rel: *mut HostRel,
    part: *const CSiftPart,
    rv: &mut CSiftTransformRootView,
) -> Result<bool, SiftError> {
    unsafe {
        if part.is_null() || sift_f2d_part_section(part, SEC_TRANSFORM_EVENT).is_null() {
            return Ok(false);
        }
        let (hblk, pgen) = ((*part).header_blk, (*part).hdr.part_gen);
        if rcache_lookup_part_try(rel, hblk, pgen, rv)? {
            return Ok(true);
        }
        let (raw, len) = read_sec_raw_try(rel, part, SEC_TRANSFORM_EVENT)?;
        note_root_read();
        if raw.is_null() {
            return Ok(false);
        }
        parse_raw_or_free(raw, len, rv)
    }
}
fn part_blocks_vec(part: *const CSiftPart) -> Result<Vec<CExtent>, SiftError> {
    unsafe {
        let (ptr_ext, n) = part_blocks_raw_try(part)?;
        if n <= 0 || ptr_ext.is_null() {
            return Ok(Vec::new());
        }
        let v = (opt_slice(ptr_ext, n as usize)).to_vec();
        pg_free(ptr_ext);
        Ok(v)
    }
}
fn part_blocks_inner(
    rel: *mut HostRel,
    part: *const CSiftPart,
    keep: *const CSiftPart,
) -> Result<Option<Vec<CExtent>>, SiftError> {
    unsafe {
        let mut rv: CSiftTransformRootView = FromZeros::new_zeroed();
        if !(read_part_root_view_try(rel, part, &mut rv)?) {
            return Ok(None);
        }
        let mut krv: CSiftTransformRootView = FromZeros::new_zeroed();
        if let Err(e) = read_part_root_view_try(rel, keep, &mut krv) {
            sift_transform_root_free(&mut rv);
            return Err(e);
        }
        let (rdir, kdir) = (
            opt_slice(rv.dir, rv.dir_hdr.ndir as usize),
            opt_slice(krv.dir, krv.dir_hdr.ndir as usize),
        );
        let diff: Vec<CSiftTransformDirEntry> = rdir
            .iter()
            .copied()
            .filter(|e| !kdir.iter().any(|k| k.event_gen == e.event_gen))
            .collect();
        sift_transform_root_free(&mut krv);
        sift_transform_root_free(&mut rv);
        let mut all_ext = part_blocks_vec(part)?;
        for de in &diff {
            let ex = with_scratch_mcxt(c"sift transform blocks".as_ptr(), |_| {
                let ep = open_part_try(rel, de.header_blk, de.event_gen)?;
                part_blocks_vec(ep)
            })?;
            all_ext.extend_from_slice(&ex);
        }
        Ok(Some(all_ext))
    }
}
pub(crate) unsafe fn sift_rs_xform_part_blocks_full(
    rel: *mut HostRel,
    part: *const CSiftPart,
    keep: *const CSiftPart,
    out_ext: &mut *mut CExtent,
    out_n: &mut c_int,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        if ok_out.is_null() {
            return Err(invalid_err("null part_blocks_full arg"));
        }
        *ok_out = false;
        let Some(all_ext) = part_blocks_inner(rel, part, keep)? else {
            return Ok(());
        };
        let ext_ptr = if all_ext.is_empty() {
            ptr::null_mut()
        } else {
            pg_dup_slice(&all_ext)?
        };
        *out_ext = ext_ptr;
        *out_n = all_ext.len() as i32;
        *ok_out = true;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_xform_verify_full(
    rel: *mut HostRel,
    root_part: *const CSiftPart,
) -> Result<(), sift_host::SiftError> {
    crate::storage::compact::runner::xform_lineage_api::sift_xform_pg_visit(19);
    if root_part.is_null() {
        return Ok(());
    }
    if unsafe { sift_f2d_part_section(root_part, SEC_TRANSFORM_EVENT) }.is_null() {
        return Ok(());
    }
    let (raw, len) = read_sec_raw_try(rel, root_part, SEC_TRANSFORM_EVENT)?;
    if raw.is_null() {
        return Ok(());
    }
    let mut rv: CSiftTransformRootView = FromZeros::new_zeroed();
    if !unsafe { parse_raw_or_free(raw, len, &mut rv)? } {
        return Ok(());
    }
    let dir = unsafe { opt_slice(rv.dir, rv.dir_hdr.ndir as usize) };
    let res = (|| -> Result<(), SiftError> {
        for de in dir {
            let mut ieb = SiftErrBuf::default();
            let st = unsafe { sift_host_check_interrupts(&mut ieb) };
            sift_pg_base::pg::error::check_status(st, &ieb)?;
            let mut ev: CSiftTransformEventView = FromZeros::new_zeroed();
            let mut ok = false;
            let st =
                unsafe { sift_rs_xform_read_event_full(rel, de, true, &mut ev, &mut ok, &mut ieb) };
            sift_pg_base::pg::error::check_status(st, &ieb)?;
            if ok {
                unsafe { sift_transform_event_free(&mut ev) };
            }
        }
        Ok(())
    })();
    unsafe { sift_transform_root_free(&mut rv) };
    res
}
pub(crate) unsafe fn sift_rs_xform_prune_full(
    rel: *mut HostRel,
    named: *const CSiftU64SetPrefix,
    min_preagg_version: u64,
    min_corr_ack_seq: u64,
) -> Result<(), SiftError> {
    unsafe {
        let mut meta_buf = [0u8; 512];
        let _ = read_meta_dir_try(rel, &mut meta_buf)?;
        let mut rv: CSiftTransformRootView = FromZeros::new_zeroed();
        if !(read_root_try(rel, &mut rv)?) || rv.dir_hdr.ndir == 0 {
            sift_transform_root_free(&mut rv);
            return Ok(());
        }
        let res = (|| -> Result<(), SiftError> {
            let Some(old_ref) = find_lineage_ref_try(rel, meta_buf.as_ptr())? else {
                return Ok(());
            };
            let mut named_keys = Vec::new();
            if !named.is_null() {
                let ns = &*named;
                if ns.n > 0 && !ns.used.is_null() && !ns.key.is_null() {
                    let slots = (ns.mask as usize).saturating_add(1);
                    let (used, keys) = (
                        opt_slice(ns.used, slots.div_ceil(64)),
                        opt_slice(ns.key, slots),
                    );
                    named_keys.reserve(ns.n as usize);
                    for (i, &k) in keys.iter().enumerate() {
                        if ((used[i >> 6] >> (i & 63)) & 1) != 0 {
                            named_keys.push(k);
                        }
                    }
                }
            }
            let rdir: Vec<SiftTransformDirEntry> = (opt_slice(rv.dir, rv.dir_hdr.ndir as usize))
                .iter()
                .map(c_dir_to_rust)
                .collect();
            let rout: Vec<OutIdxEntry> = (opt_slice(rv.out_idx, rv.dir_hdr.nout_idx as usize))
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
                    write_root_merged_inner(WriteRootMergedInnerArgs {
                        rel,
                        next_seq: rv.root.next_seq,
                        retired_seq: plan.retired_seq,
                        prev_dir: &kdir,
                        new_dir: &[],
                        prev_out: &kout,
                        new_out: &[],
                        keep_raw: true,
                    })?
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
                    let mut rel_ext =
                        part_blocks_inner(rel, old_part, new_part)?.unwrap_or_default();
                    let mut nr_mut = new_ref;
                    let nr_p = &raw mut nr_mut;
                    let or_p = &raw const old_ref;
                    let re_p = if rel_ext.is_empty() {
                        ptr::null_mut()
                    } else {
                        rel_ext.as_mut_ptr()
                    };
                    let nrel = rel_ext.len() as i32;
                    pg_try_void(move || {
                        sift_f2s_commit_lineage_cas(rel, nr_p, or_p, re_p, nrel);
                    })
                })();
                if let Err(e) = cas_res {
                    free_raw_opt(new_raw);
                    return Err(e);
                }
                rcache_install_or_invalidate(rel, &new_ref, new_raw, new_raw_len);
            }
            Ok(())
        })();
        sift_transform_root_free(&mut rv);
        res
    }
}
pub(crate) struct SiftRsXformMoveEventFullArgs {
    pub(crate) rel: *mut HostRel,
    pub(crate) slot: u32,
    pub(crate) gen_val: u64,
    pub(crate) header: u32,
    pub(crate) cut: u32,
    pub(crate) to: *const CExtent,
    pub(crate) nto: c_int,
    pub(crate) applied_out: *mut bool,
}
pub(crate) unsafe fn sift_rs_xform_move_event_full(
    SiftRsXformMoveEventFullArgs {
        rel,
        slot,
        gen_val,
        header,
        cut,
        to,
        nto,
        applied_out,
    }: SiftRsXformMoveEventFullArgs,
) -> Result<(), SiftError> {
    unsafe {
        if applied_out.is_null() {
            return Err(invalid_err("null applied_out"));
        }
        *applied_out = false;
        let (mut moved, mut old_ref) = (false, CSiftManifestScopeRef::default());
        let mut new_ref = CSiftManifestScopeRef::default();
        let mut mv: CSiftPartMove = FromZeros::new_zeroed();
        let mut old_root_ext: Vec<CExtent> = Vec::new();
        let mut new_root_ext: Vec<CExtent> = Vec::new();
        let mut new_raw: *mut u8 = ptr::null_mut();
        let (mut new_raw_len, mut eb) = (0u64, SiftErrBuf::default());
        {
            let _vac = VacReadGuard::begin(rel)?;
            let mut meta_buf = [0u8; 512];
            let _ = read_meta_dir_try(rel, &mut meta_buf)?;
            if let Some(oref) = find_lineage_ref_try(rel, meta_buf.as_ptr())? {
                old_ref = oref;
                let rp = open_part_try(rel, old_ref.header_blk, old_ref.meta_gen)?;
                let mut rv: CSiftTransformRootView = FromZeros::new_zeroed();
                if read_part_root_view_try(rel, rp, &mut rv)? {
                    let move_res = (|| -> Result<(), SiftError> {
                        if slot < rv.dir_hdr.ndir {
                            let de = *rv.dir.add(slot as usize);
                            if de.event_gen == gen_val && de.header_blk == header {
                                let ep = open_part_try(rel, header, gen_val)?;
                                let epr = &*ep;
                                if !epr.is_packed && epr.remote.is_null() {
                                    let mut dc =
                                        (opt_slice(rv.dir, rv.dir_hdr.ndir as usize)).to_vec();
                                    let rout = opt_slice(rv.out_idx, rv.dir_hdr.nout_idx as usize);
                                    old_root_ext = part_blocks_vec(rp)?;
                                    mv =
                                        pg_try(move || sift_part_move_tail(rel, ep, cut, to, nto))?;
                                    dc[slot as usize].header_blk = mv.header_blk;
                                    let (nr, nraw, nlen) =
                                        write_root_merged_inner(WriteRootMergedInnerArgs {
                                            rel,
                                            next_seq: rv.root.next_seq,
                                            retired_seq: rv.dir_hdr.retired_seq,
                                            prev_dir: &dc,
                                            new_dir: &[],
                                            prev_out: rout,
                                            new_out: &[],
                                            keep_raw: true,
                                        })?;
                                    new_ref = nr;
                                    new_raw = nraw;
                                    new_raw_len = nlen;
                                    let nrp =
                                        open_part_try(rel, new_ref.header_blk, new_ref.meta_gen)?;
                                    new_root_ext = part_blocks_vec(nrp)?;
                                    moved = true;
                                }
                            }
                        }
                        Ok(())
                    })();
                    sift_transform_root_free(&mut rv);
                    move_res?;
                }
            }
        }
        if !moved {
            if nto > 0 {
                let st = sift_f2d_fsm_release_try(rel, opt_slice(to, nto as usize), nto, &mut eb);
                sift_pg_base::pg::error::check_status(st, &eb)?;
            }
            return Ok(());
        }
        let n0 = mv.nfreed.max(0) as usize;
        let n1 = old_root_ext.len();
        let n_rel = n0 + n1;
        let rel_ext = if n_rel > 0 {
            {
                let p = pg_alloc(
                    ptr::null_mut(),
                    n_rel * core::mem::size_of::<CExtent>(),
                    false,
                )
                .cast::<CExtent>();
                if p.is_null() {
                    free_raw_opt(new_raw);
                    return Err(oom_err());
                }
                if n0 > 0 && !mv.freed.is_null() {
                    ptr::copy_nonoverlapping(mv.freed, p, n0);
                }
                if n1 > 0 {
                    ptr::copy_nonoverlapping(old_root_ext.as_ptr(), p.add(n0), n1);
                }
                p
            }
        } else {
            ptr::null_mut()
        };
        let nr_p = &raw const new_ref;
        let or_p = &raw const old_ref;
        let nrel_i = n_rel as i32;
        let commit_res =
            pg_try(move || sift_f2c_manifest_commit_scope(rel, nr_p, or_p, rel_ext, nrel_i));
        if !rel_ext.is_null() {
            pg_free(rel_ext);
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
                let _ = sift_f2d_fsm_release_try(
                    rel,
                    opt_slice(mv.made, mv.nmade as usize),
                    mv.nmade,
                    &mut eb,
                );
            }
            if !new_root_ext.is_empty() {
                let _ = sift_f2d_fsm_release_try(
                    rel,
                    opt_slice(new_root_ext.as_ptr(), (new_root_ext.len() as i32) as usize),
                    new_root_ext.len() as i32,
                    &mut eb,
                );
            }
            free_raw_opt(new_raw);
        } else {
            rcache_install_or_invalidate(rel, &new_ref, new_raw, new_raw_len);
        }
        *applied_out = applied;
        Ok(())
    }
}
