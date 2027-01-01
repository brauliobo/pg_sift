use crate::f2::storage::abi::base::{
    CDictEnc, CGranuleDesc, CPartBuf, SIFT_CELL_STR, pg_free, sift_f2d_part_buf_append_try,
    sift_f2d_part_read_tids_try, sift_f2d_xid_horizon_status,
};
use crate::f2::storage::abi::consts::{
    SIFT_CENC_DICT_CODE, SIFT_CHUNK_COMPRESSED, SIFT_ENC_MASK, SIFT_ENC_PART_DICT, SIFT_GDESC_ALL_FROZEN,
    SIFT_GDESC_SINGLE_XACT,
};
use crate::f2::storage::abi::structs::{CSiftHybridCtx, CSiftHybridOutGran};
use crate::f2::storage::common::{corrupt_err, invalid_err, oom_err};
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::hybrid::dict::{AdoptedDict, HybridDicts, HybridEpochs};
use crate::f2::storage::compact::hybrid::emit::{CSiftHybridIn, check_granule_codec_bad_inner};
use crate::f2::storage::compact::hybrid::ops::CSiftChunkRef;
use crate::f2::storage::compact::runner::hybrid::dict_api::{hyb_remap_chunk_try, remap_dict_chunk};
use crate::f2::storage::compact::runner::hybrid::init_api::{
    codec_differences, folds_granule, granule_epoch, granule_key_bounds, same_cubes,
};
use crate::f2::storage::compact::sink::sift_granule_open_part;
use crate::f2::storage::part::tid::{
    CTidHashBuild, sift_tid_hash_build_add, sift_tid_hash_build_begin, sift_tid_hash_build_end,
};
use crate::guard::opt_slice;
use crate::storage::compact::runner::pg_try::pg_try;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_f2_compact::dict::CodeMap;
use sift_f2_compact::hybrid::{HybClassItem, hyb_class_close, sort_class_items};
use sift_f2_compact::hybrid_ops::{RemapChunkRef, build_remap_granule_layout, hybrid_granule_xid_passable};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::zero::FromZeros;
use std::borrow::Cow;
const SIFT_DICT_KIND_SHIFT: u16 = 12;
/// The granules of the source parts in key order, each marked as copied or rewritten.
pub(crate) unsafe fn classify_granules(hx: &CSiftHybridCtx) -> Result<Vec<HybClassItem>, sift_host::SiftError> {
    unsafe {
        let (rel, sp, hc, kb) = (&*hx.rel, &*hx.spec, hx.hc, usize::from(hx.km.key_bytes));
        let cins = opt_slice(hx.in_parts, hx.ngens.max(0) as usize);
        let kinds = opt_slice(sp.kinds, sp.ncols.max(0) as usize);
        let dom = hx.dp.dominant as usize;
        let dom_level = cins[dom].d.level;
        let mut codec_diff = vec![vec![0u8; kinds.len()]; cins.len()];
        for (p, diffs) in codec_diff.iter_mut().enumerate().filter(|&(p, _)| p != dom) {
            for (c, diff) in diffs.iter_mut().enumerate().filter(|&(c, _)| kinds[c] == SIFT_CELL_STR as i32) {
                *diff = codec_differences(hx, p, c as c_int)?;
            }
        }
        let mut items = Vec::with_capacity(cins.iter().map(|hin| hin.ngranules as usize).sum());
        for (p, hin) in cins.iter().enumerate() {
            let diffs = codec_diff[p].iter().any(|&d| d != 0).then_some(&codec_diff[p]);
            let marks = hin.marks.get();
            let part_rewrites = hin.force_rewrite
                || marks.is_none()
                || !same_cubes(hx, p)?
                || hin.tix.is_null()
                || hin.tid_end.is_null()
                || hin.zones.is_null()
                || (hx.has_tstride && hin.tstride_sec.is_null());
            let small_rows = (*hin.part).hdr().granule_rows as u16 / 4;
            for (g_idx, gd) in opt_slice(hin.dir, hin.ngranules as usize).iter().enumerate() {
                let g = g_idx as u32;
                let row_dead = !hin.dead.all.is_null() && !(*hin.dead.all.add(g_idx)).is_null();
                let xid_valid = gd.min_xid != 0;
                let one_open_xact = (gd.flags & SIFT_GDESC_ALL_FROZEN) == 0 && (gd.flags & SIFT_GDESC_SINGLE_XACT) != 0;
                let xst = if one_open_xact && !hc.is_null() && xid_valid {
                    sift_f2d_xid_horizon_status(hc, gd.min_xid as u32)
                } else {
                    0
                };
                let xpass = hybrid_granule_xid_passable(u32::from(gd.flags), dom_level, !hc.is_null(), xid_valid, xst);
                let folds = !hx.fold.is_null() && folds_granule(hx, p, g)?;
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

pub(crate) unsafe fn sift_rs_hyb_remap_pass_full(
    hx_opaque: *const c_void,
    in_part: *const CSiftHybridIn,
    dicts: &HybridDicts,
    p: c_int,
    g: u32,
    ncols: c_int,
    gd_out: *mut CGranuleDesc,
    tid_end_out: *mut u32,
    rec_out: *mut *mut c_char,
    res: *mut CSiftCompactResult,
    remapped_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if in_part.is_null() || remapped_out.is_null() {
            return Err(invalid_err("null remap_pass_full arg"));
        }
        *remapped_out = false;
        let nc = ncols.max(0) as usize;
        let hin = &*in_part;
        let hx = &*hx_opaque.cast::<CSiftHybridCtx>();
        let changed = |map: &Option<CodeMap>| map.as_ref().is_some_and(|m| !m.identity);
        let col_needs: Vec<bool> = dicts.source(p as usize).iter().map(changed).collect();
        if !col_needs.contains(&true) {
            return Ok(());
        }
        let nchunks = nc + 1;
        let mut raw_rec = ptr::null_mut();
        let mut got_nchunks = 0;
        let mut nrows = 0u32;
        let mut c_refs = vec![CSiftChunkRef::default(); nchunks];
        let want_ptr = if rec_out.is_null() { col_needs.as_ptr() } else { ptr::null() };
        hyb_remap_chunk_try(
            hx_opaque.cast(),
            p,
            g,
            want_ptr,
            &mut raw_rec,
            &mut got_nchunks,
            &mut nrows,
            c_refs.as_mut_ptr(),
        )?;
        let needs_chunk = (0..nc).any(|c| {
            let cr = &c_refs[c + 1];
            col_needs[c]
                && (cr.enc & SIFT_ENC_MASK) == SIFT_CENC_DICT_CODE
                && (cr.enc & SIFT_ENC_PART_DICT) != 0
                && cr.nnonnull > 0
        });
        if !needs_chunk {
            pg_free(raw_rec);
            return Ok(());
        }
        let orig_gd = *hin.dir.add(g as usize);
        let mut r_refs = Vec::with_capacity(nchunks);
        let mut owned_codes: Vec<(*mut u8, usize)> = vec![(ptr::null_mut(), 0); nchunks];
        let mut remapped_cols = 0u64;
        let mut remapped_codes = 0u64;
        let loop_res = (|| -> Result<(), sift_host::SiftError> {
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
                    let codes = pg_try(|| {
                        let v = sift_granule_open_part(&*hx.rel, hin.part, raw_rec, orig_gd.data_len, &orig_gd);
                        remap_dict_chunk(&v, k as i32, (*hx.spec).compress_alg, &mut head, |codes| {
                            pg_result(hx.rel, || {
                                for code in codes {
                                    *code = i64::from(dicts.union_code(p as usize, k - 1, *code as u64)?);
                                }
                                Ok(())
                            });
                        })
                    })?;
                    cr.flags &= !SIFT_CHUNK_COMPRESSED;
                    heads.push(Cow::Owned(head));
                    owned_codes[k] = (codes.data, codes.len as usize);
                    remapped_cols += 1;
                    remapped_codes += u64::from(codes.nnonnull);
                } else {
                    heads.push(Cow::Borrowed(opt_slice(raw_rec.cast::<u8>().add(cr.off as usize), cr.len as usize)));
                }
                r_refs.push(RemapChunkRef {
                    off: cr.off,
                    len: cr.len,
                    enc: cr.enc,
                    flags: cr.flags,
                    nnonnull: cr.nnonnull,
                });
            }
            let mut body_slices = Vec::with_capacity(nchunks);
            for k in 0..nchunks {
                body_slices.push((&heads[k][..], opt_slice(owned_codes[k].0, owned_codes[k].1)));
            }
            let laid = build_remap_granule_layout(nrows, &r_refs, &body_slices, !rec_out.is_null())
                .ok_or_else(|| corrupt_err("granule remap layout overflow"))?;
            if !gd_out.is_null() {
                let mut new_gd = orig_gd;
                new_gd.data_len = laid.data_len;
                new_gd.crc32c = laid.crc32c;
                *gd_out = new_gd;
            }
            sift_pg_base::guard::write_opt(tid_end_out, laid.tid_end);
            if let Some(rec) = laid.record {
                let mut aeb = SiftErrBuf::default();
                let rptr = crate::host::sift_host_alloc_huge(ptr::null_mut(), rec.len().max(1), 0, false, &mut aeb)
                    .cast::<u8>();
                if rptr.is_null() {
                    return Err(oom_err());
                }
                sift_pg_base::guard::write_slice(rptr, rec.as_ref());
                *rec_out = rptr.cast();
            }
            if !res.is_null() {
                (*res).dict_cols_remapped += remapped_cols;
                (*res).dict_codes_remapped += remapped_codes;
            }
            *remapped_out = true;
            Ok(())
        })();
        for (p_c, _) in owned_codes {
            if !p_c.is_null() {
                pg_free(p_c);
            }
        }
        pg_free(raw_rec);
        loop_res
    }
}
pub unsafe fn sift_hybrid_tid_hash_single_pass(
    h: &crate::f2::storage::abi::structs::CSiftHybridCtx,
    grans: *const CSiftHybridOutGran,
    dir: *const CGranuleDesc,
    ng: u32,
    nrows: u64,
    len: &mut u64,
) -> *mut c_char {
    unsafe {
        let build = |out: &mut *mut c_char, err: &mut sift_abi::SiftErrBuf| {
            crate::guard::run_ffi(err, || {
                let (cins, cgrs, cdir) = (
                    opt_slice(h.in_parts, h.ngens.max(0) as usize),
                    opt_slice(grans, ng as usize),
                    opt_slice(dir, ng as usize),
                );
                let mut b = CTidHashBuild::default();
                sift_tid_hash_build_begin(&mut b, nrows, ng, len);
                for (g, og) in cgrs.iter().enumerate() {
                    let (tids, owned) = if !og.tids.is_null() {
                        (og.tids, false)
                    } else {
                        let hin = &cins[usize::from(og.src_part)];
                        let mut tp = ptr::null_mut();
                        sift_pg_base::host_result!(sift_f2d_part_read_tids_try(
                            h.rel, hin.part, hin.dir, og.src_g, &mut tp
                        ))?;
                        (tp, true)
                    };
                    sift_tid_hash_build_add(&mut b, tids, u32::from(cdir[g].nrows));
                    if owned && !tids.is_null() {
                        pg_free(tids);
                    }
                }
                *out = sift_tid_hash_build_end(&mut b, dir, ng);
                Ok(())
            })
        };
        crate::storage::common::pg_rs_call_out(h.rel, ptr::null_mut(), build)
    }
}
pub unsafe fn sift_dicts_section(dicts: *const *const CDictEnc, nc: c_int, compress_alg: c_int) -> CPartBuf {
    unsafe { dicts_section(opt_slice(dicts, nc.max(0) as usize), compress_alg, &HybridDicts::default()) }
}
unsafe fn dicts_section(ds: &[*const CDictEnc], compress_alg: c_int, plan: &HybridDicts) -> CPartBuf {
    unsafe {
        let encode = |sec_out: &mut CPartBuf, err: &mut sift_abi::SiftErrBuf| {
            crate::guard::run_ffi(err, || {
                let ncols = ds.len();
                let fsst = plan.codecs.as_ref().map_or(ptr::null_mut(), |c| c.fsst);
                let nd = (0..ncols).filter(|&c| !ds[c].is_null() || plan.adopted(c).is_some()).count();
                if nd == 0 {
                    return Ok(());
                }
                let hdr = [(nd as u32).to_le_bytes(), 0u32.to_le_bytes()].concat();
                sift_f2d_part_buf_append_try(sec_out, hdr.as_ptr(), 8)?;
                let dir_zeros = vec![0u8; nd * 24];
                sift_f2d_part_buf_append_try(sec_out, dir_zeros.as_ptr(), dir_zeros.len() as u64)?;
                let mut entries: Vec<[u8; 24]> = Vec::with_capacity(nd);
                for c in 0..ncols {
                    if !ds[c].is_null() {
                        let mut pol: crate::codec_policy::SiftCcPolicy = FromZeros::new_zeroed();
                        crate::f2::storage::granule::enc::f8::sift_cc_policy_tier(&mut pol, 2, compress_alg);
                        let ent_struct = crate::f2::storage::granule::part::write::part_put_str_dict_impl(
                            sec_out,
                            c as i32,
                            ds[c].cast(),
                            (&raw const pol).cast(),
                        )?;
                        let mut ent = [0u8; 24];
                        sift_pg_base::guard::copy_opt((&raw const ent_struct).cast::<u8>(), ent.as_mut_ptr(), 24);
                        entries.push(ent);
                    } else if let Some(AdoptedDict { raw, zstd }) = plan.adopted(c) {
                        let off = sec_out.len;
                        let kind: u16 = if *zstd { 2 } else { 1 };
                        let nchunks: u16 = kind << SIFT_DICT_KIND_SHIFT;
                        let nsym = if *zstd {
                            raw.len() as u32
                        } else if fsst.is_null() {
                            0
                        } else {
                            (*fsst.add(c)).cast::<u32>().as_ref().copied().unwrap_or(0)
                        };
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
pub unsafe fn sift_hybrid_build_dicts_section(h: &crate::f2::storage::abi::structs::CSiftHybridCtx) -> CPartBuf {
    unsafe { dicts_section(h.dp.encoders(), (*h.spec).compress_alg, &h.dp) }
}
