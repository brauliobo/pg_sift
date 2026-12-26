//! FFI bridge for `hybrid.c` (`classify_granules`, `init_inputs` dominant/pass setup),
//! `hybrid_dict.c` (`sift_hybrid_remap_pass_granule`), `hybrid_splice.c` (`sift_dicts_section`,
//! `sift_hybrid_tid_hash_single_pass`), and `hybrid_write.c` (`mstats` merge & `hyb_fill_cb`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::hybrid::{HybClassItem, hyb_class_close};
use sift_f2_compact::hybrid_codecs::sort_hyb_class_order;
use sift_f2_compact::hybrid_ops::{
    RemapChunkRef, build_remap_granule_layout, hybrid_granule_xid_passable,
};

use crate::f2d_storage_ffi::abi::{
    CDictEnc, CGranuleDesc, CPartBuf, SIFT_CELL_STR, pg_alloc, pg_free,
    sift_f2d_part_buf_append_try, sift_f2d_part_read_tids_try, sift_f2d_xid_horizon_status,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftHybClassItem, CSiftHybridOutGran, CSiftPartSpec};
use crate::f2d_storage_ffi::compact_core_ffi::hybrid_api::hyb_class_helper_try;
use crate::f2d_storage_ffi::compact_core_ffi::hybrid_dict_api::{
    hyb_remap_chunk_try, hyb_remap_encode_col_try,
};
use crate::f2d_storage_ffi::compact_exec_ffi::CSiftCompactResult;
use crate::f2d_storage_ffi::hybrid_dict_ffi::{CSiftHybEpochs, CSiftHybridDictPlan};
use crate::f2d_storage_ffi::hybrid_emit_ffi::{CSiftHybridIn, check_granule_codec_bad_inner};
use crate::f2d_storage_ffi::hybrid_ops_ffi::CSiftChunkRef;
use crate::f2d_storage_ffi::tid_ffi::{
    CTidHashBuild, sift_tid_hash_build_add, sift_tid_hash_build_begin, sift_tid_hash_build_end,
};
use crate::f2d_storage_ffi::{corrupt_err, err_from_buf, invalid_err, oom_err};
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

use crate::f2::storage::abi::consts::SIFT_CENC_DICT_CODE;
use crate::f2::storage::abi::consts::SIFT_CHUNK_COMPRESSED;
use crate::f2::storage::abi::consts::SIFT_ENC_MASK;
use crate::f2::storage::abi::consts::SIFT_ENC_PART_DICT;
use crate::f2::storage::abi::consts::SIFT_GDESC_ALL_FROZEN;
use crate::f2::storage::abi::consts::SIFT_GDESC_SINGLE_XACT;
const SIFT_DICT_KIND_SHIFT: u16 = 12;

fn hyb_class_helper(
    hx_opaque: *const c_void,
    op: c_int,
    p: c_int,
    g: u32,
    c: c_int,
    key_lo: *mut u8,
    key_hi: *mut u8,
) -> Result<(i64, bool, u8), sift_host::SiftError> {
    let (mut i64_v, mut b_v, mut u8_v) = (0i64, false, 0u8);
    // SAFETY: calls Rust `hyb_class_helper_try` directly.
    unsafe {
        hyb_class_helper_try(
            hx_opaque, op, p, g, c, key_lo, key_hi, &mut i64_v, &mut b_v, &mut u8_v,
        )?;
    }
    Ok((i64_v, b_v, u8_v))
}

/// Complete `classify_granules` (`hybrid.c`) reading `CSiftHybridIn` directly.
///
/// # Safety
/// All pointers match `hybrid.c` invariants; outputs writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_hyb_classify_granules(
    hx_opaque: *const c_void,
    rel: *mut c_void,
    in_parts: *const CSiftHybridIn,
    ngens: c_int,
    dom: c_int,
    spec: *const CSiftPartSpec,
    hc: *mut c_void,
    kb: u8,
    has_tstride: bool,
    has_fold: bool,
    items_out: *mut *mut CSiftHybClassItem,
    total_out: *mut u32,
    npass_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if spec.is_null() || items_out.is_null() || total_out.is_null() || npass_out.is_null() {
            return Err(invalid_err("null classify_granules arg"));
        }
        let np = ngens.max(0) as usize;
        // SAFETY: `spec` non-null; `in_parts` holds `np` entries.
        let sp = unsafe { &*spec };
        let nc = sp.ncols.max(0) as usize;
        // SAFETY: `sp.kinds` holds `nc` entries; `in_parts` holds `np` entries.
        let kinds = unsafe { opt_slice(sp.kinds, nc) };
        // SAFETY: `in_parts` holds `np` entries.
        let cins = unsafe { opt_slice(in_parts, np) };

        let mut total = 0usize;
        let mut codec_diff = vec![0u8; np * nc];
        let mut any_cdiff = vec![false; np];

        for (p, hin) in cins.iter().enumerate() {
            total += hin.ngranules as usize;
            if p as c_int == dom {
                continue;
            }
            for c in 0..nc {
                if kinds[c] != (SIFT_CELL_STR as i32) {
                    continue;
                }
                let (_, _, diff) = hyb_class_helper(
                    hx_opaque,
                    0,
                    p as c_int,
                    0,
                    c as c_int,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )?;
                if diff != 0 {
                    codec_diff[p * nc + c] = diff;
                    any_cdiff[p] = true;
                }
            }
        }

        let mut items: Vec<CSiftHybClassItem> = Vec::with_capacity(total.max(1));
        let dom_level = cins[dom as usize].d.level;

        for (p, hin) in cins.iter().enumerate() {
            let (_, cubes_ok, _) = hyb_class_helper(
                hx_opaque,
                1,
                p as c_int,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
            )?;
            // SAFETY: `hin.dir` holds `hin.ngranules` entries.
            let dirs = unsafe { opt_slice(hin.dir, hin.ngranules as usize) };
            let (gran_i, _, _) = hyb_class_helper(
                hx_opaque,
                5,
                p as c_int,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
            )?;
            let gran_rows_cap = gran_i as u16;

            for (g_idx, gd) in dirs.iter().enumerate() {
                let g = g_idx as u32;
                let row_dead = if hin.dead.all.is_null() {
                    false
                } else {
                    // SAFETY: `g < hin.ngranules`.
                    !(unsafe { *hin.dead.all.add(g_idx) }).is_null()
                };
                let xid_valid = gd.min_xid != 0;
                let xst = if (gd.flags & SIFT_GDESC_ALL_FROZEN) == 0
                    && (gd.flags & SIFT_GDESC_SINGLE_XACT) != 0
                    && !hc.is_null()
                    && xid_valid
                {
                    // SAFETY: queries xid horizon cache.
                    unsafe { sift_f2d_xid_horizon_status(hc, gd.min_xid as u32) }
                } else {
                    0
                };
                let xpass = hybrid_granule_xid_passable(
                    u32::from(gd.flags),
                    dom_level,
                    !hc.is_null(),
                    xid_valid,
                    xst,
                );
                let folds_g = if has_fold {
                    hyb_class_helper(
                        hx_opaque,
                        2,
                        p as c_int,
                        g,
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                    )?
                    .1
                } else {
                    false
                };
                let (ep, ep_ok, _) = hyb_class_helper(
                    hx_opaque,
                    3,
                    p as c_int,
                    g,
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )?;
                let mut rew = hin.force_rewrite
                    || !hin.km_ok
                    || !cubes_ok
                    || !xpass
                    || row_dead
                    || folds_g
                    || hin.tix.is_null()
                    || hin.tid_end.is_null()
                    || hin.zones.is_null()
                    || (has_tstride && hin.tstride_sec.is_null())
                    || !ep_ok;

                if !rew && any_cdiff[p] {
                    rew = check_granule_codec_bad_inner(
                        rel,
                        hin.part,
                        gd,
                        &codec_diff[p * nc..(p + 1) * nc],
                        nc,
                    )?;
                }

                let mut lo = [0u8; 40];
                let mut hi = [0u8; 40];
                let kbu = usize::from(kb).min(40);
                if hin.km_ok {
                    // Key marks are interleaved `[lo_g, hi_g]` at `base + g * kb * 2`.
                    let ng_in = hin.km.ngranules as usize;
                    let stride = kbu * if hin.km.has_hi { 2 } else { 1 };
                    // SAFETY: `hin.km.base` holds `ng_in * stride` bytes.
                    let km_bytes = unsafe { opt_slice(hin.km.base, ng_in.saturating_mul(stride)) };
                    let off = g_idx * stride;
                    lo[..kbu].copy_from_slice(&km_bytes[off..off + kbu]);
                    if hin.km.has_hi {
                        hi[..kbu].copy_from_slice(&km_bytes[off + kbu..off + 2 * kbu]);
                    }
                } else {
                    hyb_class_helper(
                        hx_opaque,
                        4,
                        p as c_int,
                        g,
                        0,
                        lo.as_mut_ptr(),
                        hi.as_mut_ptr(),
                    )?;
                }
                items.push(CSiftHybClassItem {
                    p: p as u16,
                    _pad0: 0,
                    g,
                    rewrite: rew,
                    epoch_ok: ep_ok,
                    small: gd.nrows < gran_rows_cap / 4,
                    _pad1: 0,
                    live_rows: 0,
                    src_nrows: 0,
                    rows_in_epoch: false,
                    _pad2: [0; 3],
                    epoch_id: ep,
                    src_col_digests: ptr::null_mut(),
                    lo,
                    hi,
                });
            }
        }

        if !items.is_empty() {
            let sort_keys: Vec<([u8; 40], [u8; 40], u16, u32)> =
                items.iter().map(|it| (it.lo, it.hi, it.p, it.g)).collect();
            let order = sort_hyb_class_order(&sort_keys, kb);
            items = order.into_iter().map(|idx| items[idx]).collect();
            let mut hitems = Vec::with_capacity(items.len());
            for it in &items {
                hitems.push(HybClassItem {
                    part_idx: it.p,
                    granule: it.g,
                    rewrite: it.rewrite,
                    epoch_ok: it.epoch_ok,
                    small: it.small,
                    epoch_id: it.epoch_id,
                    lo: it.lo,
                    hi: it.hi,
                    ..HybClassItem::default()
                });
            }
            hyb_class_close(&mut hitems, usize::from(kb));
            for (ci, hi) in items.iter_mut().zip(hitems.iter()) {
                ci.rewrite = hi.rewrite;
            }
        }
        let n_pass = items.iter().filter(|it| !it.rewrite).count() as u32;
        let alloc_n = items.len().max(1);
        let bytes = alloc_n * core::mem::size_of::<CSiftHybClassItem>();
        // SAFETY: allocates class item array in PG MemoryContext.
        let dst = unsafe { pg_alloc(ptr::null_mut(), bytes, true) }.cast::<CSiftHybClassItem>();
        if dst.is_null() {
            return Err(oom_err());
        }
        if !items.is_empty() {
            // SAFETY: `dst` holds `items.len()` elements.
            unsafe { ptr::copy_nonoverlapping(items.as_ptr(), dst, items.len()) };
        }
        // SAFETY: output pointers non-null.
        unsafe {
            *items_out = dst;
            *total_out = total as u32;
            *npass_out = n_pass;
        }
        Ok(())
    })
}

/// Scans `items[0..total]` marking pass epochs, `part_has_pass`, and `dom_has_pass` (`hybrid.c`).
///
/// # Safety
/// `items` holds `total`; `part_has_pass` holds `ngens`; `he` and `dom_has_pass_out` valid.
pub(crate) unsafe extern "C" fn sift_rs_hyb_mark_pass_epochs(
    items: *const CSiftHybClassItem,
    total: u32,
    dom: c_int,
    he: *mut CSiftHybEpochs,
    part_has_pass: *mut bool,
    ngens: c_int,
    dom_has_pass_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if he.is_null() || dom_has_pass_out.is_null() {
            return Err(invalid_err("null mark_pass_epochs arg"));
        }
        // SAFETY: `items` holds `total`; `part_has_pass` holds `ngens`.
        let its = unsafe { opt_slice(items, total as usize) };
        // SAFETY: `part_has_pass` holds `ngens` entries.
        let php = unsafe { opt_slice_mut(part_has_pass, ngens.max(0) as usize) };
        let mut dom_pass = false;
        for it in its {
            if !it.rewrite {
                // SAFETY: ensures epoch bucket exists in `he`.
                let eidx = unsafe {
                    crate::f2_derived_compact_ffi::compact_epoch::sift_hyb_epochs_ensure(
                        he.cast(),
                        it.epoch_id,
                    )
                } as usize;
                // SAFETY: `eidx < (*he).nbuckets`.
                unsafe { (*(*he).items.add(eidx)).has_pass = true };
                php[usize::from(it.p)] = true;
                if c_int::from(it.p) == dom {
                    dom_pass = true;
                }
            }
        }
        // SAFETY: `dom_has_pass_out` non-null.
        unsafe { *dom_has_pass_out = dom_pass };
        Ok(())
    })
}

/// Complete `sift_hybrid_remap_pass_granule` (`hybrid_dict.c`).
///
/// # Safety
/// All pointers match `hybrid_dict.c` invariants.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_hyb_remap_pass_full(
    hx_opaque: *const c_void,
    in_part: *const CSiftHybridIn,
    dp: *const CSiftHybridDictPlan,
    p: c_int,
    g: u32,
    ncols: c_int,
    gd_out: *mut CGranuleDesc,
    tid_end_out: *mut u32,
    rec_out: *mut *mut c_char,
    res: *mut CSiftCompactResult,
    remapped_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if in_part.is_null() || dp.is_null() || remapped_out.is_null() {
            return Err(invalid_err("null remap_pass_full arg"));
        }
        // SAFETY: `remapped_out` non-null.
        unsafe { *remapped_out = false };
        let nc = ncols.max(0) as usize;
        let pu = p as usize;
        // SAFETY: `dp` and `in_part` non-null.
        let (dplan, hin) = unsafe { (&*dp, &*in_part) };
        let mut col_needs = vec![false; nc];
        let mut any_col = false;
        for (c, slot) in col_needs.iter_mut().enumerate() {
            let idx = pu * nc + c;
            // SAFETY: `code_map` and `map_identity` hold `nparts * nc` entries.
            let need =
                unsafe { !(*dplan.code_map.add(idx)).is_null() && !*dplan.map_identity.add(idx) };
            *slot = need;
            any_col |= need;
        }
        if !any_col {
            return Ok(());
        }
        let nchunks = nc + 1;
        let mut raw_rec: *mut c_char = ptr::null_mut();
        let mut got_nchunks = 0;
        let mut nrows = 0u32;
        let mut c_refs = vec![CSiftChunkRef::default(); nchunks];
        let want_ptr = if rec_out.is_null() {
            col_needs.as_ptr()
        } else {
            ptr::null()
        };
        // SAFETY: reads granule and header chunk refs directly in Rust.
        unsafe {
            hyb_remap_chunk_try(
                hx_opaque,
                p,
                g,
                want_ptr,
                &mut raw_rec,
                &mut got_nchunks,
                &mut nrows,
                c_refs.as_mut_ptr(),
            )?;
        }
        let needs_chunk = (0..nc).any(|c| {
            let cr = &c_refs[c + 1];
            col_needs[c]
                && (cr.enc & SIFT_ENC_MASK) == SIFT_CENC_DICT_CODE
                && (cr.enc & SIFT_ENC_PART_DICT) != 0
                && cr.nnonnull > 0
        });
        if !needs_chunk {
            // SAFETY: frees PG-allocated `raw_rec`.
            unsafe { pg_free(raw_rec.cast()) };
            return Ok(());
        }

        // SAFETY: `hin.dir[g]` in bounds.
        let orig_gd = unsafe { *hin.dir.add(g as usize) };
        let mut r_refs = Vec::with_capacity(nchunks);
        let mut heads: Vec<(*const u8, usize)> = Vec::with_capacity(nchunks);
        let mut owned_codes: Vec<(*mut u8, usize)> = vec![(ptr::null_mut(), 0); nchunks];
        let mut remapped_cols = 0u64;
        let mut remapped_codes = 0u64;

        let loop_res = (|| -> Result<(), sift_host::SiftError> {
            for k in 0..nchunks {
                let mut cr = c_refs[k];
                let is_remap_col = k > 0
                    && col_needs[k - 1]
                    && (cr.enc & SIFT_ENC_MASK) == SIFT_CENC_DICT_CODE
                    && (cr.enc & SIFT_ENC_PART_DICT) != 0
                    && cr.nnonnull > 0;
                if is_remap_col {
                    let mut hptr: *const u8 = ptr::null();
                    let mut hlen = 0u64;
                    let mut cptr: *mut u8 = ptr::null_mut();
                    let mut clen = 0u64;
                    let mut nnn = 0u32;
                    // SAFETY: decodes, remaps, and re-encodes dict codes for chunk `k` directly in Rust.
                    unsafe {
                        hyb_remap_encode_col_try(
                            hx_opaque, raw_rec, &orig_gd, p, k as c_int, &mut hptr, &mut hlen,
                            &mut cptr, &mut clen, &mut nnn,
                        )?;
                    }
                    cr.flags &= !SIFT_CHUNK_COMPRESSED;
                    heads.push((hptr, hlen as usize));
                    owned_codes[k] = (cptr, clen as usize);
                    remapped_cols += 1;
                    remapped_codes += u64::from(nnn);
                } else {
                    // SAFETY: `raw_rec + cr.off` holds `cr.len` bytes.
                    heads.push((
                        unsafe { raw_rec.cast::<u8>().add(cr.off as usize) },
                        cr.len as usize,
                    ));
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
                // SAFETY: `heads[k]` and `owned_codes[k]` hold declared byte lengths.
                let hs = unsafe { opt_slice(heads[k].0, heads[k].1) };
                // SAFETY: `owned_codes[k]` holds `owned_codes[k].1` bytes.
                let cs = unsafe { opt_slice(owned_codes[k].0, owned_codes[k].1) };
                body_slices.push((hs, cs));
            }
            let laid = build_remap_granule_layout(nrows, &r_refs, &body_slices, !rec_out.is_null())
                .ok_or_else(|| corrupt_err("granule remap layout overflow"))?;
            // SAFETY: writes updated granule desc, tid_end, rec, and stats.
            unsafe {
                if !gd_out.is_null() {
                    let mut new_gd = orig_gd;
                    new_gd.data_len = laid.data_len;
                    new_gd.crc32c = laid.crc32c;
                    *gd_out = new_gd;
                }
                if !tid_end_out.is_null() {
                    *tid_end_out = laid.tid_end;
                }
                if let Some(rec) = laid.record {
                    let mut aeb = SiftErrBuf::default();
                    // SAFETY: `sift_host_alloc_huge` wraps `MCXT_ALLOC_HUGE` in `SIFT_HOST_TRY`.
                    let rptr = crate::flip5_agg_exec::sift_host_alloc_huge(
                        ptr::null_mut(),
                        rec.len().max(1),
                        0,
                        false,
                        &mut aeb,
                    )
                    .cast::<u8>();
                    if rptr.is_null() {
                        return Err(oom_err());
                    }
                    ptr::copy_nonoverlapping(rec.as_ptr(), rptr, rec.len());
                    *rec_out = rptr.cast();
                }
                if !res.is_null() {
                    (*res).dict_cols_remapped += remapped_cols;
                    (*res).dict_codes_remapped += remapped_codes;
                }
                *remapped_out = true;
            }
            Ok(())
        })();

        for (p_c, _) in owned_codes {
            if !p_c.is_null() {
                // SAFETY: frees PG-allocated encoded codes buffer.
                unsafe { pg_free(p_c.cast()) };
            }
        }
        // SAFETY: frees PG-allocated `raw_rec`.
        unsafe { pg_free(raw_rec.cast()) };
        loop_res
    })
}

/// # Safety
/// `hx`, `grans`, `dir`, and `len` must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_tid_hash_single_pass(
    hx: *const crate::f2d_storage_ffi::abi_structs::CSiftHybridCtx,
    grans: *const CSiftHybridOutGran,
    dir: *const CGranuleDesc,
    ng: u32,
    nrows: u64,
    len: *mut u64,
) -> *mut c_char {
    // SAFETY: `hx` is valid; zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        let h = &*hx;
        crate::r3_f2_pc_ffi::pg_rs_call_out(h.rel, ptr::null_mut(), |out, eb| {
            sift_rs_hyb_tid_hash_pass(
                h.rel, h.in_parts, h.ngens, grans, dir, ng, nrows, out, len, eb,
            )
        })
    }
}

/// Complete `sift_hybrid_tid_hash_single_pass` (`hybrid_splice.c`) calling `tid_ffi` directly.
///
/// # Safety
/// `in_parts`, `grans`, `dir` valid; outputs writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_hyb_tid_hash_pass(
    rel: *mut c_void,
    in_parts: *const CSiftHybridIn,
    ngens: c_int,
    grans: *const CSiftHybridOutGran,
    dir: *const CGranuleDesc,
    ng: u32,
    nrows: u64,
    out_ptr: *mut *mut c_char,
    len_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_ptr.is_null() || len_out.is_null() {
            return Err(invalid_err("null tid_hash_pass out"));
        }
        // SAFETY: input arrays match declared counts.
        let cins = unsafe { opt_slice(in_parts, ngens.max(0) as usize) };
        // SAFETY: `grans` and `dir` hold `ng` entries.
        let cgrs = unsafe { opt_slice(grans, ng as usize) };
        // SAFETY: `dir` holds `ng` entries.
        let cdir = unsafe { opt_slice(dir, ng as usize) };
        // SAFETY: zero-init `CTidHashBuild` and begin via pure Rust `tid_ffi`.
        let mut b: CTidHashBuild = unsafe { core::mem::zeroed() };
        // SAFETY: `tid_ffi` pure Rust builder.
        unsafe { sift_tid_hash_build_begin(&mut b, nrows, ng, len_out) };
        let mut eb = SiftErrBuf::default();
        for (g, og) in cgrs.iter().enumerate() {
            let (tids, owned) = if !og.tids.is_null() {
                (og.tids, false)
            } else {
                let hin = &cins[usize::from(og.src_part)];
                let mut tp: *mut u64 = ptr::null_mut();
                // SAFETY: reads granule TIDs via `sift_f2d_part_read_tids_try`.
                let st = unsafe {
                    sift_f2d_part_read_tids_try(rel, hin.part, hin.dir, og.src_g, &mut tp, &mut eb)
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                (tp, true)
            };
            // SAFETY: `tid_ffi` pure Rust builder add.
            unsafe { sift_tid_hash_build_add(&mut b, tids, u32::from(cdir[g].nrows)) };
            if owned && !tids.is_null() {
                // SAFETY: frees PG-allocated TIDs.
                unsafe { pg_free(tids.cast()) };
            }
        }
        // SAFETY: `tid_ffi` pure Rust builder finish.
        unsafe { *out_ptr = sift_tid_hash_build_end(&mut b, dir, ng) };
        Ok(())
    })
}

/// # Safety
/// `dicts` and `codecs` must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dicts_section(
    dicts: *const *const CDictEnc,
    nc: c_int,
    compress_alg: c_int,
    codecs: *const CSiftHybridDictPlan,
) -> CPartBuf {
    // SAFETY: zero live `Drop` locals; `CPartBuf` is POD; `pg_rs_call_out` handles PG errors.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(ptr::null_mut(), core::mem::zeroed(), |out, eb| {
            sift_rs_hyb_dicts_section_plan(dicts, nc, compress_alg, codecs, out, eb)
        })
    }
}

/// # Safety
/// `hx` must be a valid `SiftHybridCtx`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_build_dicts_section(
    hx: *const crate::f2d_storage_ffi::abi_structs::CSiftHybridCtx,
) -> CPartBuf {
    // SAFETY: `hx` and `hx.spec` are valid per C contract.
    unsafe {
        let h = &*hx;
        sift_dicts_section(
            h.dp.dicts.cast(),
            (*h.spec).ncols,
            (*h.spec).compress_alg,
            &h.dp,
        )
    }
}

unsafe fn sift_rs_hyb_dicts_section_plan(
    dicts: *const *const CDictEnc,
    nc: c_int,
    compress_alg: c_int,
    codecs: *const CSiftHybridDictPlan,
    sec_out: *mut CPartBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut nsyms = Vec::new();
    let (fraw, flen, iz, nsyms_ptr) = if !codecs.is_null() {
        // SAFETY: `codecs` is valid; reads `codecs.codecs->fsst[c]->nsym` when present.
        unsafe {
            let dp = &*codecs;
            let n = nc.max(0) as usize;
            nsyms.resize(n, 0u32);
            if !dp.codecs.is_null() {
                let fsst_arr = *dp.codecs.cast::<u8>().add(16).cast::<*const *const u32>();
                if !fsst_arr.is_null() {
                    for (c, slot) in nsyms.iter_mut().enumerate() {
                        let f = *fsst_arr.add(c);
                        if !f.is_null() {
                            *slot = *f;
                        }
                    }
                }
            }
            (
                dp.fsst_raw.cast_const(),
                dp.fsst_rawlen.cast_const(),
                dp.is_zstd.cast_const(),
                nsyms.as_ptr(),
            )
        }
    } else {
        (ptr::null(), ptr::null(), ptr::null(), ptr::null())
    };
    // SAFETY: `nsyms` stays live for the duration of `sift_rs_hyb_dicts_section` (which uses `ffi_guard!`).
    unsafe {
        sift_rs_hyb_dicts_section(
            dicts,
            nc,
            compress_alg,
            fraw,
            flen,
            iz,
            nsyms_ptr,
            sec_out,
            err,
        )
    }
}

/// Complete `sift_dicts_section` (`hybrid_splice.c`).
///
/// # Safety
/// `dicts` holds `nc`; `codecs` may be null; `sec_out` writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_hyb_dicts_section(
    dicts: *const *const CDictEnc,
    nc: c_int,
    compress_alg: c_int,
    fsst_raw: *const *const c_void,
    fsst_rawlen: *const u32,
    is_zstd: *const bool,
    fsst_nsyms: *const u32,
    sec_out: *mut CPartBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if sec_out.is_null() {
            return Err(invalid_err("null sec_out"));
        }
        let ncols = nc.max(0) as usize;
        // SAFETY: `dicts` holds `ncols` pointers.
        let ds = unsafe { opt_slice(dicts, ncols) };
        let has_codecs = !fsst_raw.is_null();
        let fraw = if has_codecs {
            // SAFETY: `fsst_raw` holds `ncols` pointers when `has_codecs`.
            unsafe { opt_slice(fsst_raw, ncols) }
        } else {
            &[]
        };
        let flen = if has_codecs {
            // SAFETY: `fsst_rawlen` holds `ncols` entries when `has_codecs`.
            unsafe { opt_slice(fsst_rawlen, ncols) }
        } else {
            &[]
        };
        let fzstd = if has_codecs {
            // SAFETY: `is_zstd` holds `ncols` entries when `has_codecs`.
            unsafe { opt_slice(is_zstd, ncols) }
        } else {
            &[]
        };
        let fnsym = if has_codecs {
            // SAFETY: `fsst_nsyms` holds `ncols` entries when `has_codecs`.
            unsafe { opt_slice(fsst_nsyms, ncols) }
        } else {
            &[]
        };

        let nd = (0..ncols)
            .filter(|&c| !ds[c].is_null() || (has_codecs && !fraw[c].is_null()))
            .count();
        if nd == 0 {
            return Ok(());
        }
        let mut eb = SiftErrBuf::default();
        let hdr = [(nd as u32).to_le_bytes(), 0u32.to_le_bytes()].concat();
        // SAFETY: appends 8-byte header to `sec_out`.
        let st = unsafe { sift_f2d_part_buf_append_try(sec_out, hdr.as_ptr().cast(), 8, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let dir_zeros = vec![0u8; nd * 24];
        // SAFETY: reserves `nd * 24` directory bytes.
        let st = unsafe {
            sift_f2d_part_buf_append_try(
                sec_out,
                dir_zeros.as_ptr().cast(),
                dir_zeros.len() as u64,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let mut entries: Vec<[u8; 24]> = Vec::with_capacity(nd);
        for c in 0..ncols {
            if !ds[c].is_null() {
                // SAFETY: `SiftCcPolicy` is POD; filled by `sift_cc_policy_tier`.
                let mut pol: crate::codec_policy::SiftCcPolicy = unsafe { core::mem::zeroed() };
                // SAFETY: pure Rust policy fill + direct Rust-to-Rust `part_put_str_dict_impl`.
                unsafe {
                    crate::r3_f2_gp_ffi::granule_enc_ffi::f8::sift_cc_policy_tier(
                        &mut pol,
                        2,
                        compress_alg,
                    );
                }
                let ent_struct =
                    crate::r3_f2_gp_ffi::granule_part_ffi::write::part_put_str_dict_impl(
                        sec_out,
                        c as c_int,
                        ds[c].cast(),
                        (&raw const pol).cast(),
                    )?;
                let mut ent = [0u8; 24];
                // SAFETY: `CDictsEntry` is 24-byte POD `#[repr(C)]`.
                unsafe {
                    ptr::copy_nonoverlapping(
                        (&raw const ent_struct).cast::<u8>(),
                        ent.as_mut_ptr(),
                        24,
                    );
                }
                entries.push(ent);
            } else if has_codecs && !fraw[c].is_null() {
                // SAFETY: reads current `sec_out->len`.
                let off = unsafe { (*sec_out).len };
                let kind: u16 = if fzstd[c] { 2 } else { 1 };
                let nchunks: u16 = kind << SIFT_DICT_KIND_SHIFT;
                let nsym = if fzstd[c] { flen[c] } else { fnsym[c] };
                let mut ent = [0u8; 24];
                ent[0..2].copy_from_slice(&(c as u16).to_le_bytes());
                ent[2..4].copy_from_slice(&nchunks.to_le_bytes());
                ent[4..8].copy_from_slice(&nsym.to_le_bytes());
                ent[8..16].copy_from_slice(&off.to_le_bytes());
                ent[16..24].copy_from_slice(&u64::from(flen[c]).to_le_bytes());
                entries.push(ent);
                // SAFETY: appends raw codec dictionary bytes.
                let st = unsafe {
                    sift_f2d_part_buf_append_try(
                        sec_out,
                        fraw[c].cast::<u8>(),
                        u64::from(flen[c]),
                        &mut eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                // SAFETY: pads `sec_out` to 8-byte alignment.
                let cur_len = unsafe { (*sec_out).len };
                let pad = ((8 - (cur_len & 7)) & 7) as usize;
                if pad > 0 {
                    let z = [0u8; 8];
                    // SAFETY: appends padding zeros.
                    let st = unsafe {
                        sift_f2d_part_buf_append_try(
                            sec_out,
                            z.as_ptr().cast(),
                            pad as u64,
                            &mut eb,
                        )
                    };
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &eb));
                    }
                }
            }
        }
        // SAFETY: patches `entries` at byte offset 8 inside `sec_out->data`.
        unsafe {
            let dst = (*sec_out).data.cast::<u8>().add(8);
            for (k, e) in entries.iter().enumerate() {
                ptr::copy_nonoverlapping(e.as_ptr(), dst.add(k * 24), 24);
            }
        }
        Ok(())
    })
}
