use crate::f2::storage::abi::base::{
    CDictEnc, CGranuleDesc, CPartBuf, SIFT_CELL_STR, sift_f2d_part_buf_append_try, sift_f2d_part_read_tids_try,
};
use crate::f2::storage::abi::consts::{
    SIFT_CENC_DICT_CODE, SIFT_CHUNK_COMPRESSED, SIFT_ENC_MASK, SIFT_ENC_PART_DICT, SIFT_GDESC_ALL_FROZEN,
    SIFT_GDESC_SINGLE_XACT,
};
use crate::f2::storage::abi::structs::{CSiftHybridCtx, CSiftHybridOutGran};
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::hybrid::dict::{AdoptedDict, HybridDicts, HybridEpochs};
use crate::f2::storage::compact::hybrid::emit::check_granule_codec_bad_inner;
use crate::f2::storage::compact::runner::hybrid::dict_api::{read_granule, remap_dict_chunk};
use crate::f2::storage::compact::runner::hybrid::init_api::{
    codec_differences, folds_granule, granule_epoch, granule_key_bounds, same_cubes,
};
use crate::f2::storage::part::tid::{
    CTidHashBuild, sift_tid_hash_build_add, sift_tid_hash_build_begin, sift_tid_hash_build_end,
};
use crate::guard::opt_slice;
use core::ffi::c_int;
use core::ptr;
use sift_f2_compact::dict::CodeMap;
use sift_f2_compact::hybrid::{HybClassItem, hyb_class_close, sort_class_items};
use sift_f2_compact::hybrid_ops::{RemapChunkRef, build_remap_granule_layout, hybrid_granule_xid_passable};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
use std::borrow::Cow;
const SIFT_DICT_KIND_SHIFT: u16 = 12;
/// The granules of the source parts in key order, each marked as copied or rewritten.
pub(crate) unsafe fn classify_granules(hx: &mut CSiftHybridCtx<'_>) -> Result<Vec<HybClassItem>, sift_host::SiftError> {
    unsafe {
        let (rel, sp, kb) = (hx.rel, hx.spec, usize::from(hx.km.key_bytes));
        let cins = hx.in_parts.as_slice();
        let kinds = opt_slice(sp.kinds, sp.ncols.max(0) as usize);
        let dom = hx.dp.dominant as usize;
        let dom_level = cins[dom].d.level;
        let mut codec_diff = vec![vec![0u8; kinds.len()]; cins.len()];
        for (p, diffs) in codec_diff.iter_mut().enumerate().filter(|&(p, _)| p != dom) {
            for (c, diff) in diffs.iter_mut().enumerate().filter(|&(c, _)| kinds[c] == SIFT_CELL_STR as i32) {
                *diff = codec_differences(hx, p, c as c_int)?;
            }
        }
        let mut items = Vec::with_capacity(cins.iter().map(|hin| hin.part.ngranules() as usize).sum());
        for (p, hin) in cins.iter().enumerate() {
            let diffs = codec_diff[p].iter().any(|&d| d != 0).then_some(&codec_diff[p]);
            let marks = hin.marks.get();
            let part_rewrites = hin.force_rewrite
                || marks.is_none()
                || !same_cubes(hx, p)?
                || hin.tix.is_empty()
                || hin.tid_end.is_empty()
                || hin.zones.is_empty()
                || (hx.has_tstride && hin.tstride_sec.is_none());
            let small_rows = hin.part.hdr().granule_rows as u16 / 4;
            for (g_idx, gd) in hin.dir.iter().enumerate() {
                let g = g_idx as u32;
                let row_dead = !hin.dead.all.is_null() && !(*hin.dead.all.add(g_idx)).is_null();
                let xid_valid = gd.min_xid != 0;
                let one_open_xact = (gd.flags & SIFT_GDESC_ALL_FROZEN) == 0 && (gd.flags & SIFT_GDESC_SINGLE_XACT) != 0;
                let xst = if one_open_xact && xid_valid {
                    (crate::host::bindings().crt.sift_xid_horizon_status)(hx.hc, gd.min_xid as u32)
                } else {
                    0
                };
                let xpass = hybrid_granule_xid_passable(u32::from(gd.flags), dom_level, true, xid_valid, xst);
                let folds = !hx.fold.is_none() && folds_granule(hx, p, g)?;
                let (epoch_id, epoch_ok) = granule_epoch(hx, p, g)?;
                let mut rewrite = part_rewrites || !xpass || row_dead || folds || !epoch_ok;
                if let (false, Some(diffs)) = (rewrite, diffs) {
                    rewrite = check_granule_codec_bad_inner(rel, hin.part, gd, diffs, kinds.len())?;
                }
                let (lo, hi) = if let Some((marks, high)) = marks.and_then(|marks| Some((marks, marks.hi(g)?))) {
                    let (mut lo, mut hi) = ([0u8; 40], [0u8; 40]);
                    lo[..high.len()].copy_from_slice(marks.lo(g));
                    hi[..high.len()].copy_from_slice(high);
                    (lo, hi)
                } else {
                    granule_key_bounds(hx, p, g)?
                };
                items.push(HybClassItem {
                    part_idx: p as u16,
                    granule: g,
                    rewrite,
                    epoch_ok,
                    small: gd.nrows < small_rows,
                    rows_in_epoch: false,
                    epoch_id,
                    lo,
                    hi,
                    ..HybClassItem::default()
                });
            }
        }
        sort_class_items(&mut items, kb);
        hyb_class_close(&mut items, kb);
        Ok(items)
    }
}

/// Makes the epochs of the copied granules, marks the parts that have one and tells whether part `dom` does.
pub(crate) fn mark_copied(
    items: &[HybClassItem],
    dom: c_int,
    epochs: &mut HybridEpochs,
    part_has_pass: &mut [bool],
) -> bool {
    for it in items.iter().filter(|it| !it.rewrite) {
        epochs.ensure(it.epoch_id);
        part_has_pass[usize::from(it.part_idx)] = true;
    }
    usize::try_from(dom).is_ok_and(|dom| part_has_pass[dom])
}

pub(crate) unsafe fn sift_hybrid_remap_pass_granule<'a>(
    hx: &CSiftHybridCtx<'_>,
    p: usize,
    g: u32,
    res: &mut CSiftCompactResult,
) -> Result<Option<(CGranuleDesc, u32, sift_pg_base::pg::PgSlice<'a, u8>)>, sift_host::SiftError> {
    unsafe {
        let (hin, dicts) = (&hx.in_parts[p], &hx.dp);
        let nc = dicts.ncols();
        let changed = |map: &Option<CodeMap>| map.as_ref().is_some_and(|m| !m.identity);
        let col_needs: Vec<bool> = dicts.source(p).iter().map(changed).collect();
        if !col_needs.contains(&true) {
            return Ok(None);
        }
        let orig_gd = hin.dir[g as usize];
        let raw_rec = read_granule(hx.rel, hin.part, g, &orig_gd)?;
        let reader = sift_pg_col::host::types::PartReader { rel: hx.rel, part: hin.part.open() };
        let v = crate::storage::granule::core::sift_rs_granule_open_part(
            reader,
            &raw_rec,
            Some(&*ptr::from_ref(&orig_gd).cast()),
        )?;
        let view = crate::storage::abi::GranuleViewRef::from_ref(&v);
        let c_refs = view.chunk_refs();
        let nchunks = c_refs.len();
        if nchunks != nc + 1 {
            return Err(corrupt_err("the chunk count of a granule being remapped"));
        }
        let nrows = u32::from(view.nrows());
        let needs_chunk = (0..nc).any(|c| {
            let cr = &c_refs[c + 1];
            col_needs[c]
                && (cr.enc & SIFT_ENC_MASK) == SIFT_CENC_DICT_CODE
                && (cr.enc & SIFT_ENC_PART_DICT) != 0
                && cr.nnonnull > 0
        });
        if !needs_chunk {
            return Ok(None);
        }
        let mut r_refs = Vec::with_capacity(nchunks);
        let mut owned_codes = Vec::with_capacity(nchunks);
        let mut remapped_cols = 0u64;
        let mut remapped_codes = 0u64;

        let mut heads: Vec<Cow<'_, [u8]>> = Vec::with_capacity(nchunks);
        for k in 0..nchunks {
            let mut cr = c_refs[k];
            let is_remap_col = k > 0
                && col_needs[k - 1]
                && (cr.enc & SIFT_ENC_MASK) == SIFT_CENC_DICT_CODE
                && (cr.enc & SIFT_ENC_PART_DICT) != 0
                && cr.nnonnull > 0;
            if is_remap_col {
                let mut head = Vec::new();
                let codes = remap_dict_chunk(&v, k as i32, hx.spec.compress_alg, &mut head, |codes| {
                    for code in codes {
                        *code = i64::from(dicts.union_code(p, k - 1, *code as u64)?);
                    }
                    Ok(())
                })?;
                remapped_codes += u64::from(cr.nnonnull);
                owned_codes.push(Some(codes));
                cr.flags &= !SIFT_CHUNK_COMPRESSED;
                heads.push(Cow::Owned(head));
                remapped_cols += 1;
            } else {
                heads.push(Cow::Borrowed(&raw_rec[cr.off as usize..][..cr.len as usize]));
                owned_codes.push(None);
            }
            r_refs.push(RemapChunkRef {
                off: cr.off,
                len: cr.len,
                enc: cr.enc,
                flags: cr.flags,
                nnonnull: cr.nnonnull,
            });
        }
        let body_slices: Vec<_> = heads
            .iter()
            .zip(&owned_codes)
            .map(|(head, body)| (&head[..], body.as_deref().unwrap_or_default()))
            .collect();
        let laid = build_remap_granule_layout(nrows, &r_refs, &body_slices, true)
            .ok_or_else(|| corrupt_err("granule remap layout overflow"))?;
        let bytes = laid.record.ok_or_else(|| corrupt_err("missing remapped granule"))?;
        let gd = CGranuleDesc { data_len: laid.data_len, crc32c: laid.crc32c, ..orig_gd };
        let record = crate::storage::compact::xform::ops::pg_dup_slice(&bytes)?
            .ok_or_else(|| corrupt_err("empty remapped granule"))?;
        res.dict_cols_remapped += remapped_cols;
        res.dict_codes_remapped += remapped_codes;
        Ok(Some((gd, laid.tid_end, record)))
    }
}
pub unsafe fn sift_hybrid_tid_hash_single_pass<'a>(
    h: &CSiftHybridCtx<'_>,
    grans: &[CSiftHybridOutGran],
    dir: &[CGranuleDesc],
    nrows: u64,
) -> Option<sift_pg_base::pg::PgSlice<'a, u8>> {
    unsafe {
        sift_pg_base::pg::entry::run(h.rel.as_ptr(), || {
            let ng = grans.len() as u32;
            let mut b = CTidHashBuild::default();
            let mut len = 0;
            sift_tid_hash_build_begin(&mut b, nrows, ng, &mut len);
            for (og, gd) in grans.iter().zip(dir) {
                let held;
                let tids = if !og.tids.is_null() {
                    og.tids.cast_const()
                } else {
                    let hin = &h.in_parts[usize::from(og.src_part)];
                    let reader = sift_pg_col::host::types::GranuleReader {
                        reader: sift_pg_col::host::types::PartReader { rel: h.rel, part: hin.part.open() },
                        dir: hin.dir,
                    };
                    held = sift_f2d_part_read_tids_try(reader, og.src_g)?;
                    held.as_ptr()
                };
                sift_tid_hash_build_add(&mut b, tids, u32::from(gd.nrows));
            }
            let data = sift_tid_hash_build_end(&mut b, dir.as_ptr(), ng);
            Ok(sift_pg_base::pg::PgSlice::from_raw(ptr::slice_from_raw_parts_mut(data.cast(), len as usize)))
        })
    }
}
pub unsafe fn sift_dicts_section(ds: &[Option<&CDictEnc>], compress_alg: c_int, plan: &HybridDicts) -> CPartBuf {
    unsafe {
        let encode = |sec_out: &mut CPartBuf, err: &mut sift_abi::SiftErrBuf| {
            crate::guard::run_ffi(err, || {
                let ncols = ds.len();

                let nd = (0..ncols).filter(|&c| ds[c].is_some() || plan.adopted(c).is_some()).count();
                if nd == 0 {
                    return Ok(());
                }
                let hdr = [(nd as u32).to_le_bytes(), 0u32.to_le_bytes()].concat();
                sift_f2d_part_buf_append_try(sec_out, hdr.as_ptr(), 8)?;
                let dir_zeros = vec![0u8; nd * 24];
                sift_f2d_part_buf_append_try(sec_out, dir_zeros.as_ptr(), dir_zeros.len() as u64)?;
                let mut entries: Vec<[u8; 24]> = Vec::with_capacity(nd);
                for c in 0..ncols {
                    if let Some(enc) = ds[c] {
                        let mut pol: crate::codec_policy::SiftCcPolicy = FromZeros::new_zeroed();
                        crate::f2::storage::granule::enc::cc_policy_tier_impl(&mut pol, 2, compress_alg);
                        let ent_struct = crate::f2::storage::granule::part::write::part_put_str_dict_impl(
                            sec_out,
                            c as i32,
                            &*ptr::from_ref(enc).cast(),
                            &*(&raw const pol).cast(),
                        )?;
                        let mut ent = [0u8; 24];
                        sift_pg_base::guard::copy_opt((&raw const ent_struct).cast::<u8>(), ent.as_mut_ptr(), 24);
                        entries.push(ent);
                    } else if let Some(AdoptedDict { raw, zstd }) = plan.adopted(c) {
                        let off = sec_out.len;
                        let kind: u16 = if *zstd { 2 } else { 1 };
                        let nchunks: u16 = kind << SIFT_DICT_KIND_SHIFT;
                        let nsym =
                            if *zstd { raw.len() as u32 } else { plan.fsst[c].map_or(0, |table| *table.as_ref()) };
                        let mut ent = [0u8; 24];
                        ent[0..2].copy_from_slice(&(c as u16).to_le_bytes());
                        ent[2..4].copy_from_slice(&nchunks.to_le_bytes());
                        ent[4..8].copy_from_slice(&nsym.to_le_bytes());
                        ent[8..16].copy_from_slice(&off.to_le_bytes());
                        ent[16..24].copy_from_slice(&(raw.len() as u64).to_le_bytes());
                        entries.push(ent);
                        sift_f2d_part_buf_append_try(sec_out, raw.as_ptr(), raw.len() as u64)?;
                        let cur_len = sec_out.len;
                        let pad = ((8 - (cur_len & 7)) & 7) as usize;
                        if pad > 0 {
                            let z = [0u8; 8];
                            sift_f2d_part_buf_append_try(sec_out, z.as_ptr(), pad as u64)?;
                        }
                    }
                }
                let dst = sec_out.data.add(8);
                for (k, e) in entries.iter().enumerate() {
                    sift_pg_base::guard::copy_opt(e.as_ptr(), dst.add(k * 24), 24);
                }
                Ok(())
            })
        };
        pg_global::call_out(FromZeros::new_zeroed(), encode)
    }
}
