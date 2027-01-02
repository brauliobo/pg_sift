use crate::cube::abi::{Section, record_bytes};
use crate::cube::out::ScopeOut;
use crate::f2::consts::{SIFT_OPT_STREAM_MAGIC_DSET, SIFT_OPT_STREAM_MAGIC_GROUP};
use crate::f2::scope::common::SEC_SCOPE_COW_MM;
use crate::scope::store::ScopePlaneSpan;
use crate::scope::store::chunk::em::sift_rs_f2b_em_pack;
use crate::scope::store::chunk::opt_pack::{sift_rs_f2b_pack_opt_dir, sift_rs_f2b_pack_route_subs};
use crate::scope::store::chunk::pack::{
    SIFT_SCOPE_DERIVED_LEVEL, sift_f2b_hook_opt_stats_set, small_stream, stream_level,
};
use crate::scope::store::chunk::part_plan::CSiftScopeSecEntry;
use crate::scope::store::chunk::tree_types::{CScopeChunkReader, CScopeChunkTreeHdr, CScopePackedRange, SubIndexPatch};
use crate::scope::store::impact_members::CScopeKeyRangeChunk;
use crate::scope::store::pack_par::PackScratch;
use sift_f2_scope_store::chunk_wire::{SIFT_SCOPE_BULK_LEVEL, SIFT_SCOPE_CTREE_VER_OPT_SPLIT};
use sift_host::SiftError;
fn pack_aux_subs(
    raw_obj: Section<'_>,
    start: u64,
    raw_len: u64,
    spans: &[ScopePlaneSpan],
    out: &mut dyn ScopeOut,
    has_mark: bool,
    old_ctree: *mut CScopeChunkReader,
    old_off: u64,
    old_len: u64,
    old_start: u64,
    old_raw_len: u64,
    out_off: &mut u64,
    out_len: &mut u64,
    patches: &mut Vec<SubIndexPatch>,
) -> Result<bool, SiftError> {
    if raw_len == 0 {
        return Ok(true);
    }
    if out.stopped() {
        return Ok(false);
    }
    let level = if has_mark && !small_stream(raw_len) { SIFT_SCOPE_DERIVED_LEVEL } else { stream_level(raw_len) };
    let (oo, ol, os, orl) = if old_ctree.is_null() { (0, 0, 0, 0) } else { (old_off, old_len, old_start, old_raw_len) };
    let packed = unsafe {
        crate::scope::store::pack_par_opt::pack_or_reuse_subs(
            raw_obj, start, raw_len, spans, level, out, old_ctree, oo, ol, os, orl,
        )
    }?;
    (*out_off, *out_len) = (packed.off, packed.len);
    patches.extend(packed.patch);
    Ok(true)
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) pack_tail_and_patch(
    raw_obj: Section<'_>,
    out: &mut dyn ScopeOut,
    old_ctree: *mut CScopeChunkReader,
    dir: &[CSiftScopeSecEntry],
    spans_s: &[ScopePlaneSpan],
    chunks: &[CScopeKeyRangeChunk],
    has_mark: bool,
    has_mark_reused: bool,
    route: (u64, u64),
    em: (u64, u64, u64, u64),
    dict: (u64, u64),
    meta_offs: [u64; 8],
    cth: &mut CScopeChunkTreeHdr,
    dset_rng: &mut CScopePackedRange,
    lazy_rng: &mut CScopePackedRange,
    opt_dir_rng: &mut CScopePackedRange,
    monthmap: &mut CScopePackedRange,
    mut patches: Vec<SubIndexPatch>,
) -> Result<bool, SiftError> => {
        let (route_start, route_raw_len) = route;
        let (em_start, em_raw_len, em_sec_len, pair_data) = em;
        let (dict_start, dict_raw_len) = dict;
        let [
            hdr_off,
            chunks_off,
            em_meta_off,
            dict_meta_off,
            monthmap_meta,
            dset_meta_off,
            lazy_meta_off,
            opt_dir_meta_off,
        ] = meta_offs;
        let mut em_off = 0u64;
        let mut em_len = 0u64;
        let mut dict_off = 0u64;
        let mut dict_len = 0u64;
        if route_raw_len > 0 && has_mark && !out.stopped() {
            let r_lvl =
                if !small_stream(route_raw_len) { SIFT_SCOPE_DERIVED_LEVEL } else { stream_level(route_raw_len) };
            (cth.reserved[0], cth.reserved[1]) =
                sift_rs_f2b_pack_route_subs(raw_obj, dir, route_start, route_raw_len, r_lvl, out, old_ctree.cast())?;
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
                (oct.hdr.reserved[0], oct.hdr.reserved[1], oct.route_start, end_r - oct.route_start)
            } else {
                (0, 0, 0, 0)
            };
            let mut roff = cth.reserved[0];
            let mut rlen = cth.reserved[1];
            if !pack_aux_subs(
                raw_obj,
                route_start,
                route_raw_len,
                spans_s,
                out,
                has_mark,
                old_ctree,
                oo,
                ol,
                os,
                orl,
                &mut roff,
                &mut rlen,
                &mut patches,
            )? {
                return Ok(false);
            }
            cth.reserved[0] = roff;
            cth.reserved[1] = rlen;
        }
        let mut pack_opt_rng =
            |rng: &mut CScopePackedRange, magic: u32, old_r: Option<CScopePackedRange>| -> Result<(), SiftError> {
                if rng.raw_len == 0 || out.stopped() {
                    return Ok(());
                }
                let lvl = if has_mark && !small_stream(rng.raw_len) {
                    SIFT_SCOPE_DERIVED_LEVEL
                } else {
                    stream_level(rng.raw_len)
                };
                let (obo, obl, oro, orl) =
                    old_r.map(|d| (d.blob_off, d.blob_len, d.raw_off, d.raw_len)).unwrap_or((0, 0, 0, 0));
                let packed = crate::scope::store::pack_par_opt::pack_opt_subs(
                    raw_obj,
                    rng.raw_off,
                    rng.raw_len,
                    opt_dir_rng,
                    magic,
                    lvl,
                    out,
                    old_ctree,
                    obo,
                    obl,
                    oro,
                    orl,
                )?;
                (rng.blob_off, rng.blob_len) = (packed.off, packed.len);
                patches.extend(packed.patch);
                Ok(())
            };
        let old_dset = (!old_ctree.is_null()).then(|| (*old_ctree).dset_stream);
        let old_lazy = (!old_ctree.is_null()).then(|| (*old_ctree).lazy_groups);
        pack_opt_rng(dset_rng, SIFT_OPT_STREAM_MAGIC_DSET, old_dset)?;
        pack_opt_rng(lazy_rng, SIFT_OPT_STREAM_MAGIC_GROUP, old_lazy)?;
        if opt_dir_rng.raw_len > 0 && !out.stopped() {
            (opt_dir_rng.blob_off, opt_dir_rng.blob_len) =
                sift_rs_f2b_pack_opt_dir(raw_obj, opt_dir_rng.raw_off, opt_dir_rng.raw_len, out, old_ctree.cast())?;
        }
        let (old_em_quad, old_dict_quad) = if old_ctree.is_null() {
            ((0, 0, 0, 0), (0, 0, 0, 0))
        } else {
            let oct = &*old_ctree;
            (
                (oct.em_off, oct.em_len, oct.em_start, oct.route_start - oct.em_start),
                (oct.dict_off, oct.dict_len, oct.dict_start, oct.em_start - oct.dict_start),
            )
        };
        let mut pack_aux = |out: &mut dyn ScopeOut,
                            start: u64,
                            raw_len: u64,
                            old: (u64, u64, u64, u64),
                            off_out: &mut u64,
                            len_out: &mut u64|
         -> Result<bool, SiftError> {
            pack_aux_subs(
                raw_obj,
                start,
                raw_len,
                &[],
                out,
                has_mark,
                old_ctree,
                old.0,
                old.1,
                old.2,
                old.3,
                off_out,
                len_out,
                &mut patches,
            )
        };
        if em_raw_len > 0 && has_mark {
            em_off = out.len();
            em_len = sift_rs_f2b_em_pack(raw_obj, em_start, em_raw_len, em_sec_len, pair_data, old_ctree, out)?;
        } else if !pack_aux(out, em_start, em_raw_len, old_em_quad, &mut em_off, &mut em_len)? {
            return Ok(false);
        }
        if !pack_aux(out, dict_start, dict_raw_len, old_dict_quad, &mut dict_off, &mut dict_len)? {
            return Ok(false);
        }
        if monthmap.raw_len > 0 {
            monthmap.blob_off = out.len();
            let mut reused_mm = false;
            if has_mark_reused && !old_ctree.is_null() {
                let oct = &*old_ctree;
                if !oct.cow.is_null() && oct.monthmap.raw_len == monthmap.raw_len && oct.monthmap.blob_len > 0 {
                    let same = crate::cube::pool::sift_scpool_find_source(
                        raw_obj,
                        monthmap.raw_off,
                        monthmap.raw_len,
                        old_ctree.cast(),
                    ) == Some(oct.monthmap.raw_off);
                    if same {
                        reused_mm = out.mark_reused(oct.monthmap.blob_off, oct.monthmap.blob_len, SEC_SCOPE_COW_MM)?;
                        if reused_mm {
                            monthmap.blob_len = oct.monthmap.blob_len;
                        }
                    }
                }
            }
            if !reused_mm {
                let packed = crate::scope::store::pack_par::pack_subs(
                    raw_obj,
                    monthmap.raw_off,
                    monthmap.raw_len,
                    &[],
                    SIFT_SCOPE_BULK_LEVEL,
                    out,
                    None,
                    &mut PackScratch::default(),
                )?;
                if out.stopped() {
                    return Ok(false);
                }
                monthmap.blob_len = packed.len;
                patches.extend(packed.patch);
                out.mark(monthmap.blob_off, monthmap.blob_len, SEC_SCOPE_COW_MM)?;
            }
            out.put_at(monthmap_meta, monthmap)?;
        }
        cth.chunks_off = chunks_off;
        out.put_at(hdr_off, cth)?;
        out.write_at(chunks_off, record_bytes(chunks))?;
        out.put_at(em_meta_off, &[em_off, em_len])?;
        out.put_at(dict_meta_off, &[dict_off, dict_len])?;
        out.put_at(dset_meta_off, dset_rng)?;
        out.put_at(lazy_meta_off, lazy_rng)?;
        if cth.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT {
            out.put_at(opt_dir_meta_off, opt_dir_rng)?;
        }
        for patch in &patches {
            patch.write_to(out)?;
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
        Ok(true)
    };
}
