//! FFI bridge for `transform_log.c` (`prepare_batch`, `write_root_part_merged`, `commit`/`abort`,
//! `encode_inline`).

use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::format::{SIFT_F2_FMT_2_3, SIFT_F2_FMT_2_4};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::visit::CompactVisit;
use sift_f2_compact::xform_draft_ops::{
    draft_from_legacy_slng, encode_corr_section_wire, should_skip_noop_drafts,
};
use sift_f2_compact::xform_wire::{
    OutIdxEntry, build_root_part_wire, encode_event_wire_bytes, sort_out_idx_entries,
};
use sift_f2_wire::tags::SiftSectionTag;
use sift_f2_wire::transform_log::{
    SIFT_XFORM_F_COL_LINEAGE, SIFT_XFORM_F_COMPLETE_CORR, SiftTransformColDigest,
    SiftTransformCorrection, SiftTransformDict, SiftTransformPart, SiftTransformRun,
    SiftTransformState,
};
use sift_host::SiftError;

use crate::f2b_scope_ffi::misc_utils::sift_f2s_unnamed_named;
use crate::f2b_scope_ffi::prebuilt_lineage_ffi::{
    CSiftLineageLog, sift_f2s_lineage_free, sift_rs_f2b_lineage_read,
};
use crate::f2b_scope_ffi::scan_storage_ffi::sift_f2s_release_made_quiet;
use crate::f2d_storage_ffi::abi::{
    CExtent, CSecInput, INVALID_BLOCK_NUMBER, pg_free, sift_f2d_meta_upgrade_minor_try,
};
use crate::f2d_storage_ffi::compact_core_ffi::pg_try::{pg_try, pg_try_void};
use crate::f2d_storage_ffi::compact_core_ffi::xform_log_api::{
    note_full_sort, note_root_read, note_root_write, open_part_try, part_blocks_raw_try,
    rcache_install_try, rcache_lookup_try, read_meta_dir_try, read_sec_raw_try,
    sift_transform_root_free,
};
use crate::f2d_storage_ffi::compact_visit;
use crate::f2d_storage_ffi::xform_batch_ffi::sift_transform_draft_free;
use crate::f2d_storage_ffi::xform_draft_ffi::{
    CSiftLineageGranMap, CSiftLineagePartRef, CSiftTransformDraft, write_draft_build_out,
};
use crate::f2d_storage_ffi::xform_ops_ffi::{CSiftLineageEvent, pg_dup_slice};
use crate::f2d_storage_ffi::xform_root_cache_ffi::{
    CSiftManifestScopeRef, CSiftTransformDirEntry, CSiftTransformOutEntry, CSiftTransformRootView,
};
use crate::f2d_storage_ffi::{err_from_buf, invalid_err};
use crate::ffi_guard;
use crate::guard::opt_slice;

const SEC_TRANSFORM_EVENT: u16 = SiftSectionTag::SecTransformEvent as u16;
const SEC_TRANSFORM_CORRECTIONS: u16 = SiftSectionTag::SecTransformCorrections as u16;
use crate::f2::storage::abi::consts::SIFT_SEC_FLAG_REQUIRED;
const SIFT_F23_TRANSFORM_LOG: u64 = 1 << 29;
use crate::f2::storage::abi::consts::SIFT_F25_COL_LINEAGE_DIGEST;

/// C-ABI mirror of `SiftTransformPrepared` (`transform_log.h`, 72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTransformPrepared {
    pub active: bool,
    pub _pad0: [u8; 7],
    pub sref: CSiftManifestScopeRef,
    pub new_events: *mut CSiftManifestScopeRef,
    pub nnew_events: c_int,
    pub _pad1: c_int,
    pub old_ext: *mut CExtent,
    pub nold_ext: c_int,
    pub _pad2: c_int,
    pub root_raw: *mut c_void,
    pub root_raw_len: u64,
}

/// Prefix mirror of `SiftU64Set` (`src/core/u64set.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftU64SetPrefix {
    pub key: *const u64,
    pub used: *const u64,
    pub mask: u64,
    pub n: u64,
}

const _: () = assert!(core::mem::size_of::<CSiftTransformPrepared>() == 72);
const _: () =
    assert!(core::mem::size_of::<CSiftTransformOutEntry>() == core::mem::size_of::<OutIdxEntry>());

const SIFT_SCOPE_LINEAGE_ORD: c_int = 65534;
use crate::f2::storage::abi::consts::SIFT_SCOPEREF_LINEAGE;

#[inline]
unsafe fn sift_manifest_new_gen(rel: *mut c_void, count: u32) -> u64 {
    unsafe { crate::f2::storage::compact::exec_core::adopt_api::sift_manifest_new_gen(rel, count) }
}

#[inline]
unsafe fn sift_f2s_write_sections(
    rel: *mut c_void,
    scope_ord: c_int,
    secs: *const CSecInput,
    nsec: c_int,
    meta_gen: u64,
    nrows: u32,
    guard: *mut c_void,
) -> CSiftManifestScopeRef {
    unsafe {
        crate::f2::scope::store::storage_api::sift_f2s_write_sections(
            rel,
            scope_ord,
            secs.cast(),
            nsec,
            meta_gen,
            nrows,
            guard,
        )
    }
}

fn manifest_new_gen(rel: *mut c_void) -> Result<u64, SiftError> {
    // SAFETY: allocates manifest gen under `pg_try`.
    unsafe { pg_try(move || sift_manifest_new_gen(rel, 1)) }
}

fn write_lineage_sections(
    rel: *mut c_void,
    secs: &[CSecInput],
    meta_gen: u64,
    nrows: u32,
) -> Result<CSiftManifestScopeRef, SiftError> {
    let sp = secs.as_ptr();
    let n = secs.len() as c_int;
    // SAFETY: writes lineage sections under `pg_try`.
    unsafe {
        pg_try(move || {
            let mut out = sift_f2s_write_sections(
                rel,
                SIFT_SCOPE_LINEAGE_ORD,
                sp,
                n,
                meta_gen,
                nrows,
                ptr::null_mut(),
            );
            out.flags = SIFT_SCOPEREF_LINEAGE;
            out
        })
    }
}

fn part_open_and_blocks(
    rel: *mut c_void,
    header_blk: u32,
    meta_gen: u64,
) -> Result<(*mut c_void, *mut CExtent, c_int), SiftError> {
    let part = open_part_try(rel, header_blk, meta_gen)?;
    let (exts, next) = part_blocks_raw_try(part)?;
    Ok((part, exts, next))
}

unsafe fn raw_wire_slice<'a, T>(p: *const c_void, n: u32) -> &'a [u8] {
    // SAFETY: caller guarantees `p` holds `n` `T` values.
    unsafe { opt_slice(p.cast::<u8>(), (n as usize) * core::mem::size_of::<T>()) }
}

fn encode_draft_wire(d: &CSiftTransformDraft, seq: u64, m_before: u64, m_after: u64) -> Vec<u8> {
    compact_visit(CompactVisit::EncodeEventBytes);
    // SAFETY: draft array pointers match their declared lengths and wire struct sizes.
    unsafe {
        let chunks = [
            raw_wire_slice::<SiftTransformPart>(d.srcs, d.nsrc),
            raw_wire_slice::<SiftTransformPart>(d.outs, d.nout),
            raw_wire_slice::<SiftTransformRun>(d.runs, d.nruns),
            raw_wire_slice::<SiftTransformState>(d.states, d.nstates),
            raw_wire_slice::<SiftTransformDict>(d.dicts, d.ndicts),
            raw_wire_slice::<u32>(d.codes.cast(), d.ncodes),
        ];
        let col_digs = raw_wire_slice::<SiftTransformColDigest>(d.col_digests, d.ncol_digests);
        encode_event_wire_bytes(
            d.flags,
            seq,
            m_before,
            m_after,
            d.part_id,
            d.nsrc,
            d.nout,
            d.nruns,
            d.nstates,
            d.ndicts,
            d.ncodes,
            d.ncorrections,
            d.ncol_digests,
            chunks,
            col_digs,
        )
    }
}

fn make_sec_in(tag: u16, flags: u16, data: *const c_void, len: u64) -> CSecInput {
    CSecInput {
        tag,
        flags,
        pad: 0,
        data,
        len,
        crc32c: 0,
        pad2: 0,
        fill: None,
        fill_arg: ptr::null_mut(),
    }
}

fn write_one_event_part(
    rel: *mut c_void,
    d: &CSiftTransformDraft,
    gen_val: u64,
    seq: u64,
    m_before: u64,
    m_after: u64,
) -> Result<CSiftManifestScopeRef, SiftError> {
    compact_visit(CompactVisit::AssembleLineage);
    let ev_wire = encode_draft_wire(d, seq, m_before, m_after);
    let corr_wire: Vec<u8>;
    let mut secs = [
        make_sec_in(
            SEC_TRANSFORM_EVENT,
            SIFT_SEC_FLAG_REQUIRED,
            ev_wire.as_ptr().cast(),
            ev_wire.len() as u64,
        ),
        make_sec_in(SEC_TRANSFORM_CORRECTIONS, 0, ptr::null(), 0),
    ];
    let nsec = if d.ncorrections > 0 {
        let cb_len = (d.ncorrections as usize) * core::mem::size_of::<SiftTransformCorrection>();
        // SAFETY: `d.corrs` holds `d.ncorrections` entries; `d.corr_payload` holds `d.corr_payload_bytes`.
        let cs_bytes = unsafe { opt_slice(d.corrs.cast::<u8>(), cb_len) };
        // SAFETY: `d.corr_payload` holds `d.corr_payload_bytes`.
        let cp = unsafe { opt_slice(d.corr_payload, d.corr_payload_bytes as usize) };
        corr_wire = encode_corr_section_wire(d.ncorrections, d.fold_overflow, cs_bytes, cp);
        secs[1].flags = if (d.flags & SIFT_XFORM_F_COMPLETE_CORR) != 0 {
            SIFT_SEC_FLAG_REQUIRED
        } else {
            0
        };
        secs[1].data = corr_wire.as_ptr().cast();
        secs[1].len = corr_wire.len() as u64;
        2
    } else {
        corr_wire = Vec::new();
        let _ = &corr_wire;
        1
    };
    write_lineage_sections(rel, &secs[..nsec], gen_val, d.nout)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn write_root_merged_inner(
    rel: *mut c_void,
    next_seq: u64,
    retired_seq: u64,
    prev_dir: &[CSiftTransformDirEntry],
    new_dir: &[CSiftTransformDirEntry],
    prev_out: &[CSiftTransformOutEntry],
    new_out: &[CSiftTransformOutEntry],
    keep_raw: bool,
) -> Result<(CSiftManifestScopeRef, *mut u8, u64), SiftError> {
    compact_visit(CompactVisit::WriteRootPartMerged);
    compact_visit(CompactVisit::MergeOutIdx);
    let gen_val = manifest_new_gen(rel)?;
    let to_dir_bytes = |s: &[CSiftTransformDirEntry]| -> Vec<u8> {
        let mut b = Vec::with_capacity(s.len() * 32);
        for e in s {
            b.extend_from_slice(&e.seq.to_le_bytes());
            b.extend_from_slice(&e.event_gen.to_le_bytes());
            b.extend_from_slice(&e.header_blk.to_le_bytes());
            b.extend_from_slice(&e.flags.to_le_bytes());
            b.extend_from_slice(&e.manifest_after.to_le_bytes());
        }
        b
    };
    let to_rout = |s: &[CSiftTransformOutEntry]| -> Vec<OutIdxEntry> {
        s.iter()
            .map(|o| OutIdxEntry {
                out_gen: o.out_gen,
                dir_idx: o.dir_idx,
                dst_idx: o.dst_idx,
            })
            .collect()
    };
    let pdir_b = to_dir_bytes(prev_dir);
    let ndir_b = to_dir_bytes(new_dir);
    let wire = build_root_part_wire(
        gen_val,
        next_seq,
        retired_seq,
        &pdir_b,
        prev_dir.len() as u32,
        &ndir_b,
        new_dir.len() as u32,
        &to_rout(prev_out),
        &to_rout(new_out),
    );
    let sec = make_sec_in(
        SEC_TRANSFORM_EVENT,
        SIFT_SEC_FLAG_REQUIRED,
        wire.as_ptr().cast(),
        wire.len() as u64,
    );
    let sref = write_lineage_sections(
        rel,
        core::slice::from_ref(&sec),
        gen_val,
        (prev_dir.len() + new_dir.len()) as u32,
    )?;
    note_root_write();
    let raw_p = if keep_raw {
        // SAFETY: duplicates `wire` in PG MemoryContext.
        unsafe { pg_dup_slice(&wire)? }
    } else {
        ptr::null_mut()
    };
    Ok((sref, raw_p, wire.len() as u64))
}

/// Replaces `sift_transform_write_root_part_merged` (`transform_log.c`).
///
/// # Safety
/// Input arrays match declared counts; `ref_out` writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_xform_write_root_merged_part(
    rel: *mut c_void,
    next_seq: u64,
    retired_seq: u64,
    prev_dir: *const CSiftTransformDirEntry,
    prev_ndir: u32,
    new_dir: *const CSiftTransformDirEntry,
    nnew_dir: u32,
    prev_out: *const CSiftTransformOutEntry,
    prev_nout: u32,
    new_out: *const CSiftTransformOutEntry,
    nnew_out: u32,
    ref_out: *mut CSiftManifestScopeRef,
    raw_out: *mut *mut c_void,
    raw_len_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if ref_out.is_null() {
            return Err(invalid_err("null ref_out"));
        }
        // SAFETY: input arrays match declared counts.
        let (pd, nd, po, no) = unsafe {
            (
                opt_slice(prev_dir, prev_ndir as usize),
                opt_slice(new_dir, nnew_dir as usize),
                opt_slice(prev_out, prev_nout as usize),
                opt_slice(new_out, nnew_out as usize),
            )
        };
        let keep = !raw_out.is_null() && !raw_len_out.is_null();
        let (sref, rp, rl) =
            write_root_merged_inner(rel, next_seq, retired_seq, pd, nd, po, no, keep)?;
        // SAFETY: outputs validated above.
        unsafe {
            *ref_out = sref;
            if keep {
                *raw_out = rp.cast();
                *raw_len_out = rl;
            }
        }
        Ok(())
    })
}

/// Replaces `sift_transform_encode_inline` (`transform_log.c`).
///
/// # Safety
/// `d` may be null; `raw_out` and `len_out` writable.
pub(crate) unsafe extern "C" fn sift_rs_xform_encode_inline_full(
    d: *mut CSiftTransformDraft,
    ngranules: u32,
    raw_out: *mut *mut c_void,
    len_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if raw_out.is_null() || len_out.is_null() {
            return Err(invalid_err("null encode_inline out"));
        }
        // SAFETY: zero-init outputs.
        unsafe {
            *raw_out = ptr::null_mut();
            *len_out = 0;
        }
        if d.is_null() {
            return Ok(());
        }
        // SAFETY: `d` non-null.
        let dr = unsafe { &mut *d };
        if !dr.populated || dr.nout != 1 || dr.outs.is_null() {
            return Ok(());
        }
        // SAFETY: `dr.outs` holds 1 `SiftTransformPart`.
        unsafe { (*dr.outs.cast::<SiftTransformPart>()).ngranules = ngranules };
        dr.embedded = true;
        let wire = encode_draft_wire(dr, 0, 0, 0);
        // SAFETY: allocates wire copy in PG MemoryContext.
        unsafe {
            *raw_out = pg_dup_slice(&wire)?.cast();
            *len_out = wire.len() as u64;
        }
        Ok(())
    })
}

/// Replaces `sift_transform_prepare_batch` (`transform_log.c`).
///
/// # Safety
/// `drafts` holds `ndrafts` entries; `prep_out` writable.
pub(crate) unsafe extern "C" fn sift_rs_xform_prepare_batch_full(
    rel: *mut c_void,
    drafts: *const CSiftTransformDraft,
    ndrafts: c_int,
    has_consumers: bool,
    has_dep: bool,
    prep_out: *mut CSiftTransformPrepared,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if prep_out.is_null() {
            return Err(invalid_err("null prep_out"));
        }
        // SAFETY: zero-init output.
        unsafe { *prep_out = zeroed() };
        if ndrafts <= 0 {
            return Ok(());
        }
        let nd = ndrafts as usize;
        // SAFETY: `drafts` holds `nd` entries.
        let ds = unsafe { opt_slice(drafts, nd) };
        let summaries: Vec<(u32, u32, u16)> = ds
            .iter()
            .map(|d| (d.nstates, d.ncorrections, d.flags))
            .collect();
        if should_skip_noop_drafts(has_consumers, has_dep, &summaries) {
            return Ok(());
        }

        let mut meta_buf = [0u8; 512];
        let (manifest_version, nscopes, scope_dir_blk, scope_dir_gen) =
            read_meta_dir_try(rel, &mut meta_buf)?;
        let mut eb = SiftErrBuf::default();

        // SAFETY: POD zero-init.
        let mut prev: CSiftTransformRootView = unsafe { zeroed() };
        // SAFETY: POD zero-init.
        let mut old_ref: CSiftManifestScopeRef = unsafe { zeroed() };
        let mut old_ext: *mut CExtent = ptr::null_mut();
        let mut nold_ext: c_int = 0;
        let mut found_ref = false;
        // SAFETY: non-throwing root cache lookup.
        let mut have_prev = unsafe {
            rcache_lookup_try(
                rel,
                meta_buf.as_ptr(),
                nscopes,
                scope_dir_blk,
                scope_dir_gen,
                &mut old_ref,
                &mut prev,
                &mut old_ext,
                &mut nold_ext,
                &mut found_ref,
            )?
        };
        let mut next_seq = 1u64;
        let mut retired_seq = 0u64;

        let mut legacy_dir: Vec<CSiftTransformDirEntry> = Vec::new();
        let mut legacy_out: Vec<CSiftTransformOutEntry> = Vec::new();
        let mut new_events: Vec<CSiftManifestScopeRef> = Vec::with_capacity(nd);

        if have_prev {
            if nold_ext == 0 {
                let (_, exts, n) = part_open_and_blocks(rel, old_ref.header_blk, old_ref.meta_gen)?;
                old_ext = exts;
                nold_ext = n;
            }
            next_seq = next_seq.max(prev.root.next_seq);
            retired_seq = prev.dir_hdr.retired_seq;
        } else if found_ref {
            let (old_part, oe, noe) =
                part_open_and_blocks(rel, old_ref.header_blk, old_ref.meta_gen)?;
            old_ext = oe;
            nold_ext = noe;
            let (raw, len) = read_sec_raw_try(rel, old_part, SEC_TRANSFORM_EVENT)?;
            note_root_read();
            if !raw.is_null() {
                // SAFETY: installs into root cache without throwing.
                let res = unsafe {
                    rcache_install_try(
                        rel,
                        scope_dir_gen,
                        scope_dir_blk,
                        &old_ref,
                        raw,
                        len,
                        old_ext,
                        nold_ext,
                        &mut prev,
                    )
                };
                // SAFETY: frees temporary section buffer.
                unsafe { pg_free(raw) };
                have_prev = res?;
            }
            if have_prev {
                next_seq = next_seq.max(prev.root.next_seq);
                retired_seq = prev.dir_hdr.retired_seq;
            } else {
                // SAFETY: POD zero-init.
                let mut llog: CSiftLineageLog = unsafe { zeroed() };
                let mut lok = false;
                // SAFETY: reads legacy SLNG log under `ffi_guard!`.
                let st = unsafe { sift_rs_f2b_lineage_read(rel, &mut llog, &mut lok, &mut eb) };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                if lok && llog.hdr.nevents > 0 {
                    let nev = llog.hdr.nevents as usize;
                    next_seq = next_seq.max(llog.hdr.next_seq);
                    let res = (|| -> Result<(), SiftError> {
                        // SAFETY: `llog.events` points to `nev` entries.
                        let levs =
                            unsafe { opt_slice(llog.events.cast::<CSiftLineageEvent>(), nev) };
                        for lev in levs {
                            // SAFETY: legacy lineage arrays cover `nold`, `nnew`, `nmap`.
                            let (old_s, new_s, gmap_s) = unsafe {
                                (
                                    opt_slice(
                                        lev.old_parts.cast::<CSiftLineagePartRef>(),
                                        lev.hdr.nold as usize,
                                    ),
                                    opt_slice(
                                        lev.new_parts.cast::<CSiftLineagePartRef>(),
                                        lev.hdr.nnew as usize,
                                    ),
                                    opt_slice(
                                        lev.gran_map.cast::<CSiftLineageGranMap>(),
                                        lev.hdr.nmap as usize,
                                    ),
                                )
                            };
                            let to_tup = |s: &[CSiftLineagePartRef]| -> Vec<(u64, u64, u64, u32)> {
                                compact_visit(CompactVisit::CopyLegacyPartRefs);
                                s.iter()
                                    .map(|p| (p.part_gen, p.nrows, p.ndead, p.ngranules))
                                    .collect()
                            };
                            let old_t = to_tup(old_s);
                            let new_t = to_tup(new_s);
                            let gm_t: Vec<(u64, u32, u32, u32)> = gmap_s
                                .iter()
                                .map(|g| (g.old_gen, g.old_granule, g.new_granule, g.ngranules))
                                .collect();
                            compact_visit(CompactVisit::DraftFromLegacyEvent);
                            let built =
                                draft_from_legacy_slng(lev.hdr.flags, &old_t, &new_t, &gm_t);
                            // SAFETY: zero-init temporary draft.
                            let mut ld: CSiftTransformDraft = unsafe { zeroed() };
                            // SAFETY: populates `ld` with PG-allocated arrays.
                            unsafe { write_draft_build_out(&mut ld, lev.hdr.part_id, &built)? };
                            let ev_gen = manifest_new_gen(rel)?;
                            let eref = write_one_event_part(
                                rel,
                                &ld,
                                ev_gen,
                                lev.hdr.seq,
                                lev.hdr.base_manifest_version,
                                lev.hdr.base_manifest_version.wrapping_add(1),
                            )?;
                            new_events.push(eref);
                            let dir_idx = legacy_dir.len() as u32;
                            legacy_dir.push(CSiftTransformDirEntry {
                                seq: lev.hdr.seq,
                                event_gen: eref.meta_gen,
                                header_blk: eref.header_blk,
                                flags: u32::from(ld.flags),
                                manifest_after: lev.hdr.base_manifest_version.wrapping_add(1),
                            });
                            // SAFETY: `ld.outs` holds `ld.nout` entries.
                            let outs = unsafe {
                                opt_slice(ld.outs.cast::<SiftTransformPart>(), ld.nout as usize)
                            };
                            for (o, op) in outs.iter().enumerate() {
                                legacy_out.push(CSiftTransformOutEntry {
                                    out_gen: op.generation,
                                    dir_idx,
                                    dst_idx: o as u32,
                                });
                            }
                            // SAFETY: frees temporary draft arrays.
                            unsafe { sift_transform_draft_free(&mut ld) };
                        }
                        if legacy_out.len() > 1 {
                            // SAFETY: `CSiftTransformOutEntry` and `OutIdxEntry` share layout.
                            sort_out_idx_entries(unsafe {
                                core::slice::from_raw_parts_mut(
                                    legacy_out.as_mut_ptr().cast::<OutIdxEntry>(),
                                    legacy_out.len(),
                                )
                            });
                            note_full_sort();
                        }
                        Ok(())
                    })();
                    // SAFETY: frees legacy log unconditionally.
                    unsafe { sift_f2s_lineage_free(&mut llog) };
                    res?;
                } else {
                    // SAFETY: frees legacy log unconditionally.
                    unsafe { sift_f2s_lineage_free(&mut llog) };
                }
            }
        }

        let prev_dir_sl = if have_prev {
            // SAFETY: `prev.dir` holds `prev.dir_hdr.ndir` entries.
            unsafe { opt_slice(prev.dir, prev.dir_hdr.ndir as usize) }
        } else {
            &legacy_dir
        };
        let prev_out_sl = if have_prev {
            // SAFETY: `prev.out_idx` holds `prev.dir_hdr.nout_idx` entries.
            unsafe { opt_slice(prev.out_idx, prev.dir_hdr.nout_idx as usize) }
        } else {
            &legacy_out
        };
        let prev_ndir = prev_dir_sl.len() as u32;
        let m_after = manifest_version.wrapping_add(1);
        let mut new_dir = Vec::with_capacity(nd);
        let mut new_out_r: Vec<OutIdxEntry> = Vec::new();
        let mut any_col_lineage = false;

        let build_res = (|| -> Result<(CSiftManifestScopeRef, *mut u8, u64), SiftError> {
            for (i, d) in ds.iter().enumerate() {
                any_col_lineage |= (d.flags & SIFT_XFORM_F_COL_LINEAGE) != 0 || d.ncol_digests > 0;
                let ev_gen = manifest_new_gen(rel)?;
                let seq = next_seq.max(ev_gen);
                next_seq = seq.wrapping_add(1);
                let eref = write_one_event_part(rel, d, ev_gen, seq, manifest_version, m_after)?;
                new_events.push(eref);
                let dir_idx = prev_ndir + i as u32;
                new_dir.push(CSiftTransformDirEntry {
                    seq,
                    event_gen: eref.meta_gen,
                    header_blk: eref.header_blk,
                    flags: u32::from(d.flags),
                    manifest_after: m_after,
                });
                // SAFETY: `d.outs` holds `d.nout` entries.
                let outs =
                    unsafe { opt_slice(d.outs.cast::<SiftTransformPart>(), d.nout as usize) };
                for (o, op) in outs.iter().enumerate() {
                    new_out_r.push(OutIdxEntry {
                        out_gen: op.generation,
                        dir_idx,
                        dst_idx: o as u32,
                    });
                }
            }
            if new_out_r.len() > 1 {
                sort_out_idx_entries(&mut new_out_r);
            }
            // SAFETY: upgrades minor format under `SIFT_HOST_TRY`.
            let st = unsafe {
                sift_f2d_meta_upgrade_minor_try(
                    rel,
                    SIFT_F2_FMT_2_3,
                    SIFT_F23_TRANSFORM_LOG,
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            if any_col_lineage {
                // SAFETY: upgrades minor format under `SIFT_HOST_TRY`.
                let st = unsafe {
                    sift_f2d_meta_upgrade_minor_try(
                        rel,
                        SIFT_F2_FMT_2_4,
                        SIFT_F25_COL_LINEAGE_DIGEST,
                        &mut eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
            }
            let new_out_c: Vec<CSiftTransformOutEntry> = new_out_r
                .iter()
                .map(|o| CSiftTransformOutEntry {
                    out_gen: o.out_gen,
                    dir_idx: o.dir_idx,
                    dst_idx: o.dst_idx,
                })
                .collect();
            write_root_merged_inner(
                rel,
                next_seq,
                retired_seq,
                prev_dir_sl,
                &new_dir,
                prev_out_sl,
                &new_out_c,
                true,
            )
        })();
        // SAFETY: always releases `prev` root view before returning.
        unsafe { sift_transform_root_free(&mut prev) };
        let (root_ref, root_raw, root_raw_len) = build_res?;

        let evs_ptr = if new_events.is_empty() {
            ptr::null_mut()
        } else {
            // SAFETY: allocates `new_events` in PG MemoryContext.
            unsafe { pg_dup_slice(&new_events)? }
        };
        // SAFETY: `prep_out` non-null.
        unsafe {
            *prep_out = CSiftTransformPrepared {
                active: true,
                _pad0: [0; 7],
                sref: root_ref,
                new_events: evs_ptr,
                nnew_events: new_events.len() as c_int,
                _pad1: 0,
                old_ext,
                nold_ext,
                _pad2: 0,
                root_raw: root_raw.cast(),
                root_raw_len,
            };
        }
        Ok(())
    })
}

/// Replaces `sift_transform_commit` + `sift_transform_abort` (`transform_log.c`).
///
/// # Safety
/// `prep` may be null.
pub(crate) unsafe extern "C" fn sift_rs_xform_finish_prepared(
    rel: *mut c_void,
    prep: *mut CSiftTransformPrepared,
    commit: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if prep.is_null() {
            return Ok(());
        }
        // SAFETY: `prep` non-null.
        let p = unsafe { &mut *prep };
        if p.active {
            let mut sref_local = p.sref;
            let new_evs = p.new_events;
            let nnew_evs = p.nnew_events;
            let sref_p = &raw mut sref_local;
            // SAFETY: runs scope commit/abort side effects under `pg_try`.
            unsafe {
                pg_try_void(move || {
                    if !commit {
                        sift_f2s_release_made_quiet(rel, sref_p.cast(), 1);
                        if nnew_evs > 0 && !new_evs.is_null() {
                            sift_f2s_release_made_quiet(rel, new_evs.cast(), nnew_evs);
                        }
                    }
                    sift_f2s_unnamed_named(rel);
                })?;
            }
            if commit && !p.root_raw.is_null() {
                // SAFETY: installs newly committed root bytes into root cache.
                let _ = unsafe {
                    rcache_install_try(
                        rel,
                        0,
                        INVALID_BLOCK_NUMBER,
                        &p.sref,
                        p.root_raw,
                        p.root_raw_len,
                        ptr::null(),
                        0,
                        ptr::null_mut(),
                    )
                };
            }
            p.active = false;
        }
        // SAFETY: frees PG-allocated buffers and zeroes `prep`.
        unsafe {
            if !p.root_raw.is_null() {
                pg_free(p.root_raw);
            }
            if !p.new_events.is_null() {
                pg_free(p.new_events.cast());
            }
            if !p.old_ext.is_null() {
                pg_free(p.old_ext.cast());
            }
            *p = zeroed();
        }
        Ok(())
    })
}
