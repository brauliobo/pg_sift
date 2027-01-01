use crate::f2::consts::SEC_TRANSFORM_EVENT;
use crate::f2::storage::abi::PartViewRef;
use crate::f2::storage::abi::base::{CExtent, INVALID_BLOCK_NUMBER, sift_f2d_fsm_release_try};
use crate::f2::storage::abi::consts::SIFT_SCOPE_LINEAGE_ORD;
use crate::f2::storage::abi::structs::CSiftPart;
use crate::f2::storage::common::invalid_err;
use crate::f2::storage::compact::runner::pg_try::{pg_try, pg_try_void};
use crate::f2::storage::compact::runner::xform_log_api::{
    find_lineage_ref_try, note_root_read, parse_root_bytes_try, rcache_install_or_invalidate, rcache_lookup_part_try,
    read_meta_dir_try, read_root_try, sift_transform_root_free, with_open_part, with_scratch_mcxt,
};
use crate::f2::storage::compact::xform::batch::{sift_rs_xform_read_event_full, sift_transform_event_free};
use crate::f2::storage::compact::xform::log::{CSiftU64SetPrefix, write_root_merged_inner};
use crate::f2::storage::compact::xform::ops::{
    c_dir_to_rust, c_out_to_rust, pg_dup_slice, read_xform_event_via_c, rust_dir_to_c, rust_out_to_c,
};
use crate::f2::storage::compact::xform::root_cache::{
    CSiftManifestScopeRef, CSiftTransformDirEntry, CSiftTransformOutEntry, CSiftTransformRootView,
};
/// C-ABI mirror of `SiftPartMove` (`src/col/f2/meta.h`, 40 bytes).
use crate::f2::storage::part::base::format_abi::CPartMove as CSiftPartMove;
use crate::f2::storage::root::pg_prims::VacReadGuard;
use crate::guard::opt_slice;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_compact::xform::{RootDirData, compute_prune_plan};
use sift_f2_compact::xform_wire::OutIdxEntry;
use sift_f2_wire::transform_log::SiftTransformDirEntry;
use sift_host::SiftError;
const _: () = assert!(core::mem::size_of::<CSiftPartMove>() == 40);
#[inline]
unsafe fn sift_f2s_commit_lineage_cas(
    rel: *mut HostRel,
    new_ref: *mut CSiftManifestScopeRef,
    old_ref: *const CSiftManifestScopeRef,
    rel_ext: *mut CExtent,
    nrel: c_int,
) {
    unsafe { crate::host::sift_f2s_commit_lineage_cas(rel, new_ref, old_ref, rel_ext.cast(), nrel) };
}
use crate::f2::storage::compact::runner::pg_leaves::sift_f2c_manifest_commit_scope;
fn read_part_root_view_try(
    rel: &HostRel,
    part: PartViewRef<'_>,
    rv: &mut CSiftTransformRootView,
) -> Result<bool, SiftError> {
    let Some(section) = part.section(SEC_TRANSFORM_EVENT) else { return Ok(false) };
    if unsafe { rcache_lookup_part_try(rel, part.header_blk(), part.part_gen(), rv) }? {
        return Ok(true);
    }
    let raw = section.read(rel)?;
    note_root_read();
    let Some(view) = (unsafe { parse_root_bytes_try(raw.cast(), raw.len() as u64) })? else { return Ok(false) };
    *rv = view;
    Ok(true)
}
fn part_blocks_inner(
    rel: &HostRel,
    part: PartViewRef<'_>,
    keep: Option<PartViewRef<'_>>,
) -> Result<Option<Vec<CExtent>>, SiftError> {
    unsafe {
        let mut rv: CSiftTransformRootView = sift_pg_base::zero::FromZeros::new_zeroed();
        if !(read_part_root_view_try(rel, part, &mut rv)?) {
            return Ok(None);
        }
        let mut krv: CSiftTransformRootView = sift_pg_base::zero::FromZeros::new_zeroed();
        if let Some(keep) = keep
            && let Err(e) = read_part_root_view_try(rel, keep, &mut krv)
        {
            sift_transform_root_free(&mut rv);
            return Err(e);
        }
        let (rdir, kdir) = (opt_slice(rv.dir, rv.dir_hdr.ndir as usize), opt_slice(krv.dir, krv.dir_hdr.ndir as usize));
        let diff: Vec<CSiftTransformDirEntry> =
            rdir.iter().copied().filter(|e| !kdir.iter().any(|k| k.event_gen == e.event_gen)).collect();
        sift_transform_root_free(&mut krv);
        sift_transform_root_free(&mut rv);
        let mut all_ext = part.blocks();
        for de in &diff {
            let ex = with_scratch_mcxt(c"sift transform blocks", |_| {
                with_open_part(rel, de.header_blk, de.event_gen, |ep| Ok(ep.blocks()))
            })?;
            all_ext.extend(ex);
        }
        Ok(Some(all_ext))
    }
}
pub(crate) unsafe fn sift_rs_xform_part_blocks_full(
    rel: &HostRel,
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
        let Some(part) = PartViewRef::from_ptr(part) else { return Ok(()) };
        let Some(all_ext) = part_blocks_inner(rel, part, PartViewRef::from_ptr(keep))? else {
            return Ok(());
        };
        let ext_ptr = if all_ext.is_empty() { ptr::null_mut() } else { pg_dup_slice(&all_ext)? };
        *out_ext = ext_ptr;
        *out_n = all_ext.len() as c_int;
        *ok_out = true;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_xform_verify_full(
    rel: &HostRel,
    root_part: *const CSiftPart,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::storage::compact::runner::xform_lineage_api::sift_xform_pg_visit(19);
        let Some(section) = PartViewRef::from_ptr(root_part).and_then(|p| p.section(SEC_TRANSFORM_EVENT)) else {
            return Ok(());
        };
        let raw = section.read(rel)?;
        let Some(mut rv) = parse_root_bytes_try(raw.cast(), raw.len() as u64)? else { return Ok(()) };
        let dir = opt_slice(rv.dir, rv.dir_hdr.ndir as usize);
        let res = (|| -> Result<(), SiftError> {
            for de in dir {
                sift_pg_base::pg::check_interrupts()?;
                if let Some(mut ev) = sift_rs_xform_read_event_full(rel, de, true)? {
                    sift_transform_event_free(&mut ev);
                }
            }
            Ok(())
        })();
        sift_transform_root_free(&mut rv);
        res
    }
}
pub(crate) unsafe fn sift_rs_xform_prune_full(
    rel: &HostRel,
    named: *const CSiftU64SetPrefix,
    min_preagg_version: u64,
    min_corr_ack_seq: u64,
) -> Result<(), SiftError> {
    unsafe {
        let mut meta_buf = [0u8; 512];
        let _ = read_meta_dir_try(rel, &mut meta_buf)?;
        let mut rv: CSiftTransformRootView = sift_pg_base::zero::FromZeros::new_zeroed();
        if !(read_root_try(rel, &mut rv)?) || rv.dir_hdr.ndir == 0 {
            sift_transform_root_free(&mut rv);
            return Ok(());
        }
        let res = (|| -> Result<(), SiftError> {
            let Some(old_ref) = find_lineage_ref_try(rel, &meta_buf)? else {
                return Ok(());
            };
            let mut named_keys = Vec::new();
            if !named.is_null() {
                let ns = &*named;
                if ns.n > 0 && !ns.used.is_null() && !ns.key.is_null() {
                    let slots = (ns.mask as usize).saturating_add(1);
                    let (used, keys) = (opt_slice(ns.used, slots.div_ceil(64)), opt_slice(ns.key, slots));
                    named_keys.reserve(ns.n as usize);
                    for (i, &k) in keys.iter().enumerate() {
                        if ((used[i >> 6] >> (i & 63)) & 1) != 0 {
                            named_keys.push(k);
                        }
                    }
                }
            }
            let rdir: Vec<SiftTransformDirEntry> =
                (opt_slice(rv.dir, rv.dir_hdr.ndir as usize)).iter().map(c_dir_to_rust).collect();
            let rout: Vec<OutIdxEntry> =
                (opt_slice(rv.out_idx, rv.dir_hdr.nout_idx as usize)).iter().map(c_out_to_rust).collect();
            let root_data = RootDirData {
                next_seq: rv.root.next_seq,
                retired_seq: rv.dir_hdr.retired_seq,
                dir: rdir,
                out_idx: rout,
            };
            let plan = compute_prune_plan(&root_data, &named_keys, min_preagg_version, min_corr_ack_seq, |de| {
                read_xform_event_via_c(rel, de, false)
            })?;
            if plan.changed {
                let kdir: Vec<CSiftTransformDirEntry> = plan.kept_dir.iter().map(rust_dir_to_c).collect();
                let kout: Vec<CSiftTransformOutEntry> = plan.kept_out_idx.iter().map(rust_out_to_c).collect();
                let (new_ref, wire) = if !kdir.is_empty() {
                    write_root_merged_inner(rel, rv.root.next_seq, plan.retired_seq, &kdir, &[], &kout, &[])?
                } else {
                    (
                        CSiftManifestScopeRef {
                            scope_ord: SIFT_SCOPE_LINEAGE_ORD,
                            flags: 0,
                            pad: 0,
                            header_blk: INVALID_BLOCK_NUMBER,
                            meta_gen: 0,
                        },
                        Vec::new(),
                    )
                };
                {
                    let mut rel_ext = with_open_part(rel, old_ref.header_blk, old_ref.meta_gen, |old| {
                        if kdir.is_empty() {
                            part_blocks_inner(rel, old, None)
                        } else {
                            with_open_part(rel, new_ref.header_blk, new_ref.meta_gen, |new| {
                                part_blocks_inner(rel, old, Some(new))
                            })
                        }
                    })?
                    .unwrap_or_default();
                    let mut nr_mut = new_ref;
                    let nr_p = &raw mut nr_mut;
                    let or_p = &raw const old_ref;
                    let re_p = if rel_ext.is_empty() { ptr::null_mut() } else { rel_ext.as_mut_ptr() };
                    let nrel = rel_ext.len() as c_int;
                    pg_try_void(move || {
                        sift_f2s_commit_lineage_cas(rel.as_ptr(), nr_p, or_p, re_p, nrel);
                    })?;
                }
                rcache_install_or_invalidate(rel, &new_ref, &wire);
            }
            Ok(())
        })();
        sift_transform_root_free(&mut rv);
        res
    }
}

pub(crate) unsafe fn sift_rs_xform_move_event_full(
    rel: &HostRel,
    slot: u32,
    gen_val: u64,
    header: u32,
    cut: u32,
    to: *const CExtent,
    nto: c_int,
    applied_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        if applied_out.is_null() {
            return Err(invalid_err("null applied_out"));
        }
        *applied_out = false;
        let (mut moved, mut old_ref) = (false, CSiftManifestScopeRef::default());
        let mut new_ref = CSiftManifestScopeRef::default();
        let mut mv: CSiftPartMove = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut old_root_ext: Vec<CExtent> = Vec::new();
        let mut new_root_ext: Vec<CExtent> = Vec::new();
        let mut wire = Vec::new();
        {
            let _vac = VacReadGuard::begin(rel.as_ptr())?;
            let mut meta_buf = [0u8; 512];
            let _ = read_meta_dir_try(rel, &mut meta_buf)?;
            if let Some(oref) = find_lineage_ref_try(rel, &meta_buf)? {
                old_ref = oref;
                with_open_part(rel, old_ref.header_blk, old_ref.meta_gen, |rp| {
                    let mut rv: CSiftTransformRootView = sift_pg_base::zero::FromZeros::new_zeroed();
                    if !read_part_root_view_try(rel, rp, &mut rv)? {
                        return Ok(());
                    }
                    let dir = opt_slice(rv.dir, rv.dir_hdr.ndir as usize);
                    let result = match dir.get(slot as usize) {
                        Some(de) if de.event_gen == gen_val && de.header_blk == header => {
                            with_open_part(rel, header, gen_val, |ep| {
                                if ep.is_packed() || ep.remote().is_some() {
                                    return Ok(());
                                }
                                old_root_ext = rp.blocks();
                                crate::storage::part::base::sift_r3_part_move_tail_guarded(
                                    rel,
                                    ep.as_ptr(),
                                    cut,
                                    to,
                                    nto,
                                    ptr::null_mut(),
                                    &mut mv,
                                )?;
                                let mut dc = dir.to_vec();
                                dc[slot as usize].header_blk = mv.header_blk;
                                let rout = opt_slice(rv.out_idx, rv.dir_hdr.nout_idx as usize);
                                (new_ref, wire) = write_root_merged_inner(
                                    rel,
                                    rv.root.next_seq,
                                    rv.dir_hdr.retired_seq,
                                    &dc,
                                    &[],
                                    rout,
                                    &[],
                                )?;
                                new_root_ext =
                                    with_open_part(rel, new_ref.header_blk, new_ref.meta_gen, |p| Ok(p.blocks()))?;
                                moved = true;
                                Ok(())
                            })
                        }
                        _ => Ok(()),
                    };
                    sift_transform_root_free(&mut rv);
                    result
                })?;
            }
        }
        if !moved {
            if nto > 0 {
                sift_f2d_fsm_release_try(rel.as_ptr(), opt_slice(to, nto.max(0) as usize), nto)?;
            }
            return Ok(());
        }
        let mut release = opt_slice(mv.freed, mv.nfreed.max(0) as usize).to_vec();
        release.extend(old_root_ext);
        let nr_p = &raw const new_ref;
        let or_p = &raw const old_ref;
        let nrel = release.len() as c_int;
        let ext = if release.is_empty() { ptr::null() } else { release.as_ptr() };
        let applied = pg_try(move || sift_f2c_manifest_commit_scope(rel.as_ptr(), nr_p, or_p, ext, nrel))?;
        if !applied {
            if mv.nmade > 0 && !mv.made.is_null() {
                let _ = sift_f2d_fsm_release_try(rel.as_ptr(), opt_slice(mv.made, mv.nmade.max(0) as usize), mv.nmade);
            }
            if !new_root_ext.is_empty() {
                let _ = sift_f2d_fsm_release_try(rel.as_ptr(), &new_root_ext, new_root_ext.len() as c_int);
            }
        } else {
            rcache_install_or_invalidate(rel, &new_ref, &wire);
        }
        *applied_out = applied;
        Ok(())
    }
}
