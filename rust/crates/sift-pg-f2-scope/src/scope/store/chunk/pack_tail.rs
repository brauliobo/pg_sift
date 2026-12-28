use crate::f2::consts::{SIFT_OPT_STREAM_MAGIC_DSET, SIFT_OPT_STREAM_MAGIC_GROUP};
use crate::f2::scope::common::SEC_SCOPE_COW_MM;
use crate::scope::store::chunk::em::{SiftRsF2bEmPackArgs, sift_rs_f2b_em_pack};
use crate::scope::store::chunk::opt_pack::{
    SiftRsF2bPackRouteSubsArgs, sift_rs_f2b_pack_opt_dir, sift_rs_f2b_pack_route_subs,
};
use crate::scope::store::chunk::pack::{
    SIFT_SCOPE_DERIVED_LEVEL, sift_f2b_hook_opt_stats_set, sift_f2b_hook_write_at_or_si,
    sift_f2b_hook_write_stopped, small_stream, stream_level,
};
use crate::scope::store::chunk::pack_main::out_len_of;
use crate::scope::store::chunk::part_pack::sift_f2b_hook_write_mark;
use crate::scope::store::chunk::part_plan::CSiftScopeSecEntry;
use crate::scope::store::chunk::planes_io::{
    sift_f2b_hook_write_add_len, sift_f2b_hook_write_mark_reused,
};
use crate::scope::store::chunk::tree_types::{
    CScopeChunkReader, CScopeChunkTreeHdr, CScopePackedRange, CScopeSubChunk, CScopeSubIndexPatch,
};
use crate::scope::store::impact_members::CScopeKeyRangeChunk;
use crate::scope::store::{CScopePlaneSpan, CSiftScopeSection, host_pfree, status_to_err};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_f2_scope_store::chunk_wire::{SIFT_SCOPE_BULK_LEVEL, SIFT_SCOPE_CTREE_VER_OPT_SPLIT};
use sift_host::SiftError;
use sift_pg_base::host_result;
struct PackAuxSubsArgs<'a0, 'a1, 'a2, 'a3> {
    raw_obj: *const CSiftScopeSection,
    start: u64,
    raw_len: u64,
    spans: &'a0 [CScopePlaneSpan],
    out: *mut crate::cube::abi::SiftScopeWriteC,
    has_mark: bool,
    old_ctree: *mut CScopeChunkReader,
    old_off: u64,
    old_len: u64,
    old_start: u64,
    old_raw_len: u64,
    out_off: &'a1 mut u64,
    out_len: &'a2 mut u64,
    patches: &'a3 mut Vec<CScopeSubIndexPatch>,
}
fn pack_aux_subs(
    PackAuxSubsArgs {
        raw_obj,
        start,
        raw_len,
        spans,
        out,
        has_mark,
        old_ctree,
        old_off,
        old_len,
        old_start,
        old_raw_len,
        out_off,
        out_len,
        patches,
    }: PackAuxSubsArgs<'_, '_, '_, '_>,
) -> Result<bool, SiftError> {
    if raw_len == 0 {
        return Ok(true);
    }
    if unsafe { sift_f2b_hook_write_stopped(&*out) } {
        return Ok(false);
    }
    *out_off = out_len_of(out);
    let level = if has_mark && !small_stream(raw_len) {
        SIFT_SCOPE_DERIVED_LEVEL
    } else {
        stream_level(raw_len)
    };
    let mut patch = CScopeSubIndexPatch::default();
    let mut plen = 0u64;
    let mut eb = SiftErrBuf::default();
    let (oo, ol, os, orl) = if old_ctree.is_null() {
        (0, 0, 0, 0)
    } else {
        (old_off, old_len, old_start, old_raw_len)
    };
    let st = unsafe {
        crate::guard::run_ffi(&mut eb, || {
            crate::scope::store::pack_par_opt::sift_rs_f2b_pack_or_reuse_subs(
                crate::scope::store::pack_par_opt::SiftRsF2bPackOrReuseSubsArgs {
                    raw_obj,
                    start,
                    raw_len,
                    spans_ptr: if spans.is_empty() {
                        ptr::null()
                    } else {
                        spans.as_ptr()
                    },
                    nspans: spans.len() as u32,
                    level,
                    out,
                    old_ctree,
                    old_blob_off: oo,
                    old_blob_len: ol,
                    old_raw_off: os,
                    old_raw_len: orl,
                    new_blob_off: out_off,
                    patch: &mut patch,
                    bytes_out: &mut plen,
                },
            )
        })
    };
    status_to_err(st, &eb)?;
    *out_len = plen;
    if !patch.index.is_null() {
        patches.push(patch);
    }
    Ok(true)
}
pub(crate) fn free_patches(patches: &mut Vec<CScopeSubIndexPatch>) {
    for p in patches.drain(..) {
        if !p.index.is_null() {
            unsafe { host_pfree(p.index) };
        }
    }
}
pub(crate) struct PackTailArgs<'a> {
    pub(crate) raw_obj: *const CSiftScopeSection,
    pub(crate) out: *mut crate::cube::abi::SiftScopeWriteC,
    pub(crate) old_ctree: *mut CScopeChunkReader,
    pub(crate) dir: &'a [CSiftScopeSecEntry],
    pub(crate) spans_s: &'a [CScopePlaneSpan],
    pub(crate) chunks: &'a [CScopeKeyRangeChunk],
    pub(crate) has_mark: bool,
    pub(crate) has_mark_reused: bool,
    pub(crate) route_start: u64,
    pub(crate) route_raw_len: u64,
    pub(crate) em_start: u64,
    pub(crate) em_raw_len: u64,
    pub(crate) em_sec_len: u64,
    pub(crate) pair_data: u64,
    pub(crate) dict_start: u64,
    pub(crate) dict_raw_len: u64,
    pub(crate) hdr_off: u64,
    pub(crate) chunks_off: u64,
    pub(crate) em_meta_off: u64,
    pub(crate) dict_meta_off: u64,
    pub(crate) monthmap_meta: u64,
    pub(crate) dset_meta_off: u64,
    pub(crate) lazy_meta_off: u64,
    pub(crate) opt_dir_meta_off: u64,
}
pub(crate) fn pack_tail_and_patch(
    a: &PackTailArgs<'_>,
    cth: &mut CScopeChunkTreeHdr,
    dset_rng: &mut CScopePackedRange,
    lazy_rng: &mut CScopePackedRange,
    opt_dir_rng: &mut CScopePackedRange,
    monthmap: &mut CScopePackedRange,
    patches: &mut Vec<CScopeSubIndexPatch>,
) -> Result<bool, SiftError> {
    unsafe {
        let raw_obj = a.raw_obj;
        let out = a.out;
        let old_ctree = a.old_ctree;
        let dir = a.dir;
        let nsec = dir.len();
        let spans_s = a.spans_s;
        let chunks = a.chunks;
        let has_mark = a.has_mark;
        let has_mark_reused = a.has_mark_reused;
        let route_start = a.route_start;
        let route_raw_len = a.route_raw_len;
        let em_start = a.em_start;
        let em_raw_len = a.em_raw_len;
        let em_sec_len = a.em_sec_len;
        let pair_data = a.pair_data;
        let dict_start = a.dict_start;
        let dict_raw_len = a.dict_raw_len;
        let hdr_off = a.hdr_off;
        let chunks_off = a.chunks_off;
        let em_meta_off = a.em_meta_off;
        let dict_meta_off = a.dict_meta_off;
        let monthmap_meta = a.monthmap_meta;
        let dset_meta_off = a.dset_meta_off;
        let lazy_meta_off = a.lazy_meta_off;
        let opt_dir_meta_off = a.opt_dir_meta_off;
        let mut em_off = 0u64;
        let mut em_len = 0u64;
        let mut dict_off = 0u64;
        let mut dict_len = 0u64;
        let stopped = || sift_f2b_hook_write_stopped(&*out);
        if route_raw_len > 0 && has_mark && !stopped() {
            let r_lvl = if !small_stream(route_raw_len) {
                SIFT_SCOPE_DERIVED_LEVEL
            } else {
                stream_level(route_raw_len)
            };
            sift_rs_f2b_pack_route_subs(SiftRsF2bPackRouteSubsArgs {
                raw_obj,
                dir_ptr: dir.as_ptr(),
                nsec: nsec as u32,
                route_start,
                route_raw_len,
                level: r_lvl,
                out,
                old_ctree: old_ctree.cast(),
                out_off: &mut cth.reserved[0],
                bytes_out: &mut cth.reserved[1],
            })?;
        } else {
            let (oo, ol, os, orl) = if !old_ctree.is_null() {
                let oct = &*old_ctree;
                let end_r = if oct.dset_stream.raw_len > 0 {
                    oct.dset_stream.raw_off
                } else if oct.lazy_groups.raw_len > 0 {
                    oct.lazy_groups.raw_off
                } else {
                    oct.tail_start
                };
                (
                    oct.hdr.reserved[0],
                    oct.hdr.reserved[1],
                    oct.route_start,
                    end_r - oct.route_start,
                )
            } else {
                (0, 0, 0, 0)
            };
            let mut roff = cth.reserved[0];
            let mut rlen = cth.reserved[1];
            if !pack_aux_subs(PackAuxSubsArgs {
                raw_obj,
                start: route_start,
                raw_len: route_raw_len,
                spans: spans_s,
                out,
                has_mark,
                old_ctree,
                old_off: oo,
                old_len: ol,
                old_start: os,
                old_raw_len: orl,
                out_off: &mut roff,
                out_len: &mut rlen,
                patches,
            })? {
                free_patches(patches);
                return Ok(false);
            }
            cth.reserved[0] = roff;
            cth.reserved[1] = rlen;
        }
        let mut pack_opt_rng = |rng: &mut CScopePackedRange,
                                magic: u32,
                                old_r: Option<CScopePackedRange>|
         -> Result<(), SiftError> {
            if rng.raw_len == 0 || stopped() {
                return Ok(());
            }
            let lvl = if has_mark && !small_stream(rng.raw_len) {
                SIFT_SCOPE_DERIVED_LEVEL
            } else {
                stream_level(rng.raw_len)
            };
            let (obo, obl, oro, orl) = old_r
                .map(|d| (d.blob_off, d.blob_len, d.raw_off, d.raw_len))
                .unwrap_or((0, 0, 0, 0));
            let mut patch = CScopeSubIndexPatch::default();
            crate::scope::store::pack_par_opt::sift_rs_f2b_pack_opt_subs(
                crate::scope::store::pack_par_opt::SiftRsF2bPackOptSubsArgs {
                    raw_obj,
                    start: rng.raw_off,
                    raw_len: rng.raw_len,
                    opt_dir_ptr: opt_dir_rng as *const CScopePackedRange,
                    expect_magic: magic,
                    level: lvl,
                    out,
                    old_ctree,
                    old_blob_off: obo,
                    old_blob_len: obl,
                    old_raw_off: oro,
                    old_raw_len: orl,
                    new_blob_off: &mut rng.blob_off,
                    patch: &mut patch,
                    bytes_out: &mut rng.blob_len,
                },
            )?;
            if !patch.index.is_null() {
                patches.push(patch);
            }
            Ok(())
        };
        let old_dset = (!old_ctree.is_null()).then(|| (*old_ctree).dset_stream);
        let old_lazy = (!old_ctree.is_null()).then(|| (*old_ctree).lazy_groups);
        pack_opt_rng(dset_rng, SIFT_OPT_STREAM_MAGIC_DSET, old_dset)?;
        pack_opt_rng(lazy_rng, SIFT_OPT_STREAM_MAGIC_GROUP, old_lazy)?;
        if opt_dir_rng.raw_len > 0 && !stopped() {
            sift_rs_f2b_pack_opt_dir(
                raw_obj,
                opt_dir_rng.raw_off,
                opt_dir_rng.raw_len,
                out,
                old_ctree.cast(),
                &mut opt_dir_rng.blob_off,
                &mut opt_dir_rng.blob_len,
            )?;
        }
        let mut pack_aux_region = |start: u64,
                                   raw_len: u64,
                                   old_quad: (u64, u64, u64, u64),
                                   blob_off: &mut u64,
                                   blob_len: &mut u64|
         -> Result<bool, SiftError> {
            let ok = pack_aux_subs(PackAuxSubsArgs {
                raw_obj,
                start,
                raw_len,
                spans: &[],
                out,
                has_mark,
                old_ctree,
                old_off: old_quad.0,
                old_len: old_quad.1,
                old_start: old_quad.2,
                old_raw_len: old_quad.3,
                out_off: blob_off,
                out_len: blob_len,
                patches,
            })?;
            if !ok {
                free_patches(patches);
            }
            Ok(ok)
        };
        let (old_em_quad, old_dict_quad) = if old_ctree.is_null() {
            ((0, 0, 0, 0), (0, 0, 0, 0))
        } else {
            let oct = &*old_ctree;
            (
                (
                    oct.em_off,
                    oct.em_len,
                    oct.em_start,
                    oct.route_start - oct.em_start,
                ),
                (
                    oct.dict_off,
                    oct.dict_len,
                    oct.dict_start,
                    oct.em_start - oct.dict_start,
                ),
            )
        };
        if em_raw_len > 0 && has_mark {
            em_off = out_len_of(out);
            sift_rs_f2b_em_pack(SiftRsF2bEmPackArgs {
                raw: raw_obj,
                start: em_start,
                len: em_raw_len,
                section_len: em_sec_len,
                pair_data,
                old_ctree: old_ctree.cast(),
                out,
                bytes_out: &mut em_len,
            })?;
        } else if !pack_aux_region(em_start, em_raw_len, old_em_quad, &mut em_off, &mut em_len)? {
            return Ok(false);
        }
        if !pack_aux_region(
            dict_start,
            dict_raw_len,
            old_dict_quad,
            &mut dict_off,
            &mut dict_len,
        )? {
            return Ok(false);
        }
        if monthmap.raw_len > 0 {
            monthmap.blob_off = out_len_of(out);
            let mut reused_mm = false;
            if has_mark_reused && !old_ctree.is_null() {
                let oct = &*old_ctree;
                if !oct.cow.is_null()
                    && oct.monthmap.raw_len == monthmap.raw_len
                    && oct.monthmap.blob_len > 0
                {
                    let same = crate::cube::pool::sift_scpool_find_source(
                        raw_obj.cast(),
                        monthmap.raw_off,
                        monthmap.raw_len,
                        old_ctree.cast(),
                    ) == Some(oct.monthmap.raw_off);
                    if same {
                        let ok = sift_pg_base::guard::host_out(false, |output, eb| {
                            sift_f2b_hook_write_mark_reused(
                                &*out,
                                oct.monthmap.blob_off,
                                oct.monthmap.blob_len,
                                SEC_SCOPE_COW_MM,
                                output,
                                eb,
                            )
                        })?;
                        if ok {
                            monthmap.blob_len = oct.monthmap.blob_len;
                            sift_f2b_hook_write_add_len(out, monthmap.blob_len);
                            reused_mm = true;
                        }
                    }
                }
            }
            if !reused_mm {
                let mut patch = CScopeSubIndexPatch::default();
                crate::scope::store::pack_par::sift_rs_f2b_pack_subs_to(
                    crate::scope::store::pack_par::SiftRsF2bPackSubsToArgs {
                        raw_obj,
                        start: monthmap.raw_off,
                        raw_len: monthmap.raw_len,
                        spans: ptr::null(),
                        nspans: 0,
                        level: SIFT_SCOPE_BULK_LEVEL,
                        out,
                        raw_crc_out: ptr::null_mut(),
                        patch: &mut patch,
                        plen_out: &mut monthmap.blob_len,
                    },
                )?;
                if stopped() {
                    if !patch.index.is_null() {
                        patches.push(patch);
                    }
                    free_patches(patches);
                    return Ok(false);
                }
                if !patch.index.is_null() {
                    patches.push(patch);
                }
                sift_f2b_hook_write_mark(
                    out,
                    monthmap.blob_off,
                    monthmap.blob_len,
                    SEC_SCOPE_COW_MM,
                )?;
            }
            host_result!(sift_f2b_hook_write_at_or_si(
                out,
                monthmap_meta,
                core::ptr::from_ref(monthmap).cast(),
                size_of::<CScopePackedRange>() as u64
            ))?;
        }
        cth.chunks_off = chunks_off;
        let patch_at = |off: u64, ptr_data: *const c_void, plen: u64| -> Result<(), SiftError> {
            let mut peb = SiftErrBuf::default();
            let st = sift_f2b_hook_write_at_or_si(out, off, ptr_data.cast(), plen, &mut peb);
            status_to_err(st, &peb)
        };
        patch_at(
            hdr_off,
            core::ptr::from_ref(cth).cast(),
            size_of::<CScopeChunkTreeHdr>() as u64,
        )?;
        patch_at(
            chunks_off,
            chunks.as_ptr().cast(),
            core::mem::size_of_val(chunks) as u64,
        )?;
        patch_at(em_meta_off, (&raw const em_off).cast(), 8)?;
        patch_at(em_meta_off + 8, (&raw const em_len).cast(), 8)?;
        patch_at(dict_meta_off, (&raw const dict_off).cast(), 8)?;
        patch_at(dict_meta_off + 8, (&raw const dict_len).cast(), 8)?;
        patch_at(
            dset_meta_off,
            core::ptr::from_ref(dset_rng).cast(),
            size_of::<CScopePackedRange>() as u64,
        )?;
        patch_at(
            lazy_meta_off,
            core::ptr::from_ref(lazy_rng).cast(),
            size_of::<CScopePackedRange>() as u64,
        )?;
        if cth.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT {
            patch_at(
                opt_dir_meta_off,
                core::ptr::from_ref(opt_dir_rng).cast(),
                size_of::<CScopePackedRange>() as u64,
            )?;
        }
        for p in patches.iter() {
            patch_at(
                p.idx_off,
                p.index.cast(),
                u64::from(p.nsub) * (size_of::<CScopeSubChunk>() as u64),
            )?;
        }
        #[cfg(feature = "testing")]
        {
            sift_f2b_hook_opt_stats_set(dset_rng.blob_len as i64, lazy_rng.blob_len as i64);
            let st = crate::scope::store::chunk::tree_types::sift_f2_scope_chunk_stats.as_ptr();
            (*st).hot_packed_bytes = chunks.iter().map(|c| i64::from(c.hot_len)).sum();
            (*st).cold_packed_bytes = chunks.iter().map(|c| i64::from(c.cold_len)).sum();
            (*st).header_packed_bytes = i64::from(cth.hot_hdr_len);
            (*st).route_packed_bytes = cth.reserved[1] as i64;
            (*st).entity_month_packed_bytes = em_len as i64;
            (*st).dict_packed_bytes = dict_len as i64;
            (*st).monthmap_packed_bytes = monthmap.blob_len as i64;
        }
        #[cfg(not(feature = "testing"))]
        let _ = sift_f2b_hook_opt_stats_set;
        free_patches(patches);
        Ok(true)
    }
}
