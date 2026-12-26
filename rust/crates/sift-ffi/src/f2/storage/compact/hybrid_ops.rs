//! FFI bridge for `sift-f2-compact::hybrid_ops` backing
//! `src/col/f2/compact/{hybrid,hybrid_write,hybrid_encode,hybrid_dict,hybrid_lookup,hybrid_point}.c`.

use core::ffi::{c_char, c_int};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::hybrid_ops::{
    EmitGranSummary, HybLineageItem, SIFT_KEY_BYTES_MAX, choose_subrange_splits,
    classify_granule_xids, compute_emit_dir_layout, compute_time_strides, compute_zone_f8,
    compute_zone_int, hybrid_parts_disjoint, hybrid_pass_should_freeze,
    match_interleave_rew_lineage, pack_str_dict_flat, plan_hyb_fill_chunks,
};

use crate::f2d_storage_ffi::abi::{
    CColIn, CDictEnc, CGranuleDesc, CRowVer, SIFT_CELL_F8, SIFT_CELL_INT, pg_alloc,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftHybClassItem, CSiftHybridOutGran, CSiftPartDesc};
use crate::f2d_storage_ffi::xform_ops_ffi::pg_dup_slice;
use crate::f2d_storage_ffi::{invalid_err, oom_err};
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

/// C-ABI mirror of `SiftZone` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftZone {
    pub lo_bits: u64,
    pub hi_bits: u64,
    pub nnull: u32,
    pub flags: u32,
}

pub use sift_abi::ffi::CSiftTimeStride;

/// C-ABI mirror of `SiftChunkRef` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftChunkRef {
    pub off: u32,
    pub len: u32,
    pub enc: u16,
    pub flags: u16,
    pub nnonnull: u32,
}

/// C-ABI output step for `sift_rs_hyb_fill_plan`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CHybFillStep {
    pub gran_idx: u32,
    pub _pad: u32,
    pub out_off: usize,
    pub in_rec_off: usize,
    pub copy_len: usize,
    pub zero_len: usize,
}

/// C-ABI input for `sift_rs_hyb_remap_layout` per-chunk head/codes slices.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CHybRemapSlice {
    pub head: *const u8,
    pub head_len: u64,
    pub codes: *const u8,
    pub codes_len: u64,
}

/// C-ABI mirror of `SiftDerivedListHdr` (prefix + full 64 bytes? Wait — check via opaque bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CHybXidOut {
    pub all_frozen: bool,
    pub single_xact: bool,
    pub _pad: [u8; 2],
    pub lo_xid: u32,
    pub hi_xid: u32,
    pub single_cmin: u32,
}

const _: () = assert!(core::mem::size_of::<CSiftZone>() == 24);
const _: () = assert!(core::mem::size_of::<CSiftTimeStride>() == 16);
const _: () = assert!(core::mem::size_of::<CSiftChunkRef>() == 16);

/// Multi-way key-disjoint subrange split planner (`choose_subrange_splits`).
///
/// # Safety
/// `grans` holds `ng` entries; `cuts_out` holds `max_cuts` entries; `ncuts_out` writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_hyb_choose_splits(
    nkey_cols: u8,
    lead_kind: u8,
    key_bytes: u8,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    cuts_out: *mut u32,
    max_cuts: c_int,
    ncuts_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if ncuts_out.is_null() {
            return Err(invalid_err("null ncuts_out"));
        }
        // SAFETY: `grans` holds `ng` entries.
        let gs = unsafe { opt_slice(grans, ng as usize) };
        let lens: Vec<u32> = gs.iter().map(|g| g.gd.data_len).collect();
        let los: Vec<[u8; SIFT_KEY_BYTES_MAX]> = gs.iter().map(|g| g.key_lo).collect();
        let his: Vec<[u8; SIFT_KEY_BYTES_MAX]> = gs.iter().map(|g| g.key_hi).collect();
        let cuts = choose_subrange_splits(
            nkey_cols,
            lead_kind,
            key_bytes,
            &lens,
            &los,
            &his,
            max_cuts.max(0) as usize,
        );
        // SAFETY: `cuts_out` holds at least `max_cuts` entries.
        let dst = unsafe { opt_slice_mut(cuts_out, max_cuts.max(0) as usize) };
        let n = cuts.len().min(dst.len());
        dst[..n].copy_from_slice(&cuts[..n]);
        // SAFETY: `ncuts_out` is non-null.
        unsafe { *ncuts_out = n as c_int };
        Ok(())
    })
}

/// Checks if `at[0..ngens)` are keyed and strictly key-disjoint (`sift_compact_hybrid_parts_disjoint`).
///
/// Direct C-ABI export of `sift_compact_hybrid_parts_disjoint` (`hybrid_write.c`).
///
/// # Safety
/// `at` holds `ngens` pointers to `SiftPartDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_hybrid_parts_disjoint(
    at: *const *const CSiftPartDesc,
    ngens: c_int,
) -> bool {
    let n = ngens.max(0) as usize;
    if n <= 1 || at.is_null() {
        return true;
    }
    // SAFETY: `at` holds `n` non-null pointers.
    let ptrs = unsafe { opt_slice(at, n) };
    let mut flags = Vec::with_capacity(n);
    let mut los = Vec::with_capacity(n);
    let mut his = Vec::with_capacity(n);
    for &p in ptrs {
        if p.is_null() {
            return false;
        }
        // SAFETY: `p` is non-null.
        let d = unsafe { &*p };
        flags.push(d.flags);
        los.push(d.key_lo);
        his.push(d.key_hi);
    }
    hybrid_parts_disjoint(&flags, &los, &his)
}

/// Live `sift_hybrid_pass_freeze_gd` decision backed by `hybrid_pass_should_freeze`.
pub(crate) extern "C" fn sift_rs_hyb_should_freeze(
    gd_flags: u32,
    has_hc: bool,
    xid_status: c_int,
) -> bool {
    hybrid_pass_should_freeze(gd_flags, has_hc, xid_status)
}

/// Plans streaming copy/zero chunks for `hyb_fill_cb`.
///
/// # Safety
/// `dir` holds `ng` entries; `cur_at_inout`, `reset_out`, `steps_out`, `nsteps_out` writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_hyb_fill_plan(
    dir: *const CGranuleDesc,
    ng: u32,
    cur_at_inout: *mut u32,
    off: u64,
    n: u64,
    reset_out: *mut bool,
    steps_out: *mut *mut CHybFillStep,
    nsteps_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if cur_at_inout.is_null()
            || reset_out.is_null()
            || steps_out.is_null()
            || nsteps_out.is_null()
        {
            return Err(invalid_err("null hyb_fill_plan arg"));
        }
        // SAFETY: `dir` holds `ng` entries.
        let ds = unsafe { opt_slice(dir, ng as usize) };
        let offs: Vec<u64> = ds.iter().map(|d| d.data_off).collect();
        let lens: Vec<u32> = ds.iter().map(|d| d.data_len).collect();
        // SAFETY: `cur_at_inout` is non-null.
        let mut at = unsafe { *cur_at_inout };
        let (reset, steps) = plan_hyb_fill_chunks(&offs, &lens, &mut at, off, n);
        let c_steps: Vec<CHybFillStep> = steps
            .into_iter()
            .map(|s| CHybFillStep {
                gran_idx: s.gran_idx,
                _pad: 0,
                out_off: s.out_off,
                in_rec_off: s.in_rec_off,
                copy_len: s.copy_len,
                zero_len: s.zero_len,
            })
            .collect();
        // SAFETY: writes outputs in caller's PG MemoryContext.
        unsafe {
            *cur_at_inout = at;
            *reset_out = reset;
            *steps_out = pg_dup_slice(&c_steps)?;
            *nsteps_out = c_steps.len() as u32;
        }
        Ok(())
    })
}

/// Applies 1:1 rewritten-granule lineage matches onto `out[0..ng)` (`interleave_side`).
///
/// # Safety
/// `items` holds `total` entries; `out` holds `ng` entries.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_hyb_match_rew_lineage(
    items: *const CSiftHybClassItem,
    total: u32,
    epoch_id: i64,
    key_bytes: u8,
    out: *mut CSiftHybridOutGran,
    ng: u32,
    aborted_dropped: u64,
    cross_granule: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `items` holds `total` entries; `out` holds `ng` entries.
        let c_items = unsafe { opt_slice(items, total as usize) };
        // SAFETY: `out` holds `ng` mutable entries.
        let outs = unsafe { opt_slice_mut(out, ng as usize) };
        let mut li = Vec::with_capacity(c_items.len());
        for it in c_items {
            li.push(HybLineageItem {
                p: it.p,
                g: it.g,
                rewrite: it.rewrite,
                epoch_ok: it.epoch_ok,
                rows_in_epoch: it.rows_in_epoch,
                live_rows: it.live_rows,
                epoch_id: it.epoch_id,
                lo: it.lo,
                hi: it.hi,
            });
        }
        let is_pass: Vec<bool> = outs.iter().map(|o| o.is_pass).collect();
        let nrows: Vec<u32> = outs.iter().map(|o| u32::from(o.gd.nrows)).collect();
        let matched = match_interleave_rew_lineage(
            &li,
            epoch_id,
            key_bytes,
            &is_pass,
            &nrows,
            aborted_dropped,
            cross_granule,
        );
        for (gi, src_part, src_g) in matched {
            let og = &mut outs[gi as usize];
            og.has_lineage_src = true;
            og.src_part = src_part;
            og.src_g = src_g;
        }
        Ok(())
    })
}

/// Computes `xmin`/`cmin` summary and optional `SiftRowVer[]` for one re-encoded granule.
///
/// # Safety
/// `xmin`/`cmin` hold `cnt` entries; output pointers writable.
pub(crate) unsafe extern "C" fn sift_rs_hyb_classify_xids(
    xmin: *const u32,
    cmin: *const u32,
    cnt: c_int,
    out: *mut CHybXidOut,
    vers_out: *mut *mut CRowVer,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out.is_null() {
            return Err(invalid_err("null xid out"));
        }
        let n = cnt.max(0) as usize;
        // SAFETY: `xmin` and `cmin` hold `n` entries.
        let xs = unsafe { opt_slice(xmin, n) };
        // SAFETY: `cmin` holds `n` entries.
        let cs = unsafe { opt_slice(cmin, n) };
        let s = classify_granule_xids(xs, cs);
        // SAFETY: `out` is non-null.
        unsafe {
            *out = CHybXidOut {
                all_frozen: s.all_frozen,
                single_xact: s.single_xact,
                _pad: [0; 2],
                lo_xid: s.lo_xid,
                hi_xid: s.hi_xid,
                single_cmin: s.single_cmin,
            };
        }
        if !vers_out.is_null() {
            if !s.all_frozen && !s.single_xact && n > 0 {
                let vers: Vec<CRowVer> = (0..n)
                    .map(|r| CRowVer {
                        xmin: xs[r],
                        cmin: cs[r],
                    })
                    .collect();
                // SAFETY: allocates `vers` in PG MemoryContext.
                unsafe { *vers_out = pg_dup_slice(&vers)? };
            } else {
                // SAFETY: `vers_out` is non-null.
                unsafe { *vers_out = ptr::null_mut() };
            }
        }
        Ok(())
    })
}

/// Computes per-column zone maps, `km_broken`, and optional time strides for `sift_hybrid_encode_slice`.
///
/// # Safety
/// `gcols` holds `nc` `CColIn`; `chunk_encs` holds `nc` u16; `sort_cols` holds `nsort` i32.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_hyb_encode_zones_and_strides(
    gcols: *const CColIn,
    nc: c_int,
    cnt: c_int,
    chunk_encs: *const u16,
    sort_cols: *const u16,
    nsort_km: c_int,
    time_col: c_int,
    zones_out: *mut *mut CSiftZone,
    km_broken_out: *mut bool,
    tstrides_out: *mut *mut CSiftTimeStride,
    ntstrides_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if zones_out.is_null() || km_broken_out.is_null() {
            return Err(invalid_err("null zones/km_broken out"));
        }
        let ncols = nc.max(0) as usize;
        let nrows = cnt.max(0) as usize;
        // SAFETY: `gcols` holds `ncols` entries; `chunk_encs` holds `ncols` entries.
        let cols = unsafe { opt_slice(gcols, ncols) };
        // SAFETY: `chunk_encs` holds `ncols` entries.
        let encs = unsafe { opt_slice(chunk_encs, ncols) };
        let mut zones = vec![CSiftZone::default(); ncols.max(1)];

        for c in 0..ncols {
            let col = &cols[c];
            let nv = if col.group1 > 0 {
                let g = (col.group1 - 1) as usize;
                // SAFETY: `eoff` holds `nrows + 1` offsets for grouped column.
                let eoff = unsafe { opt_slice(cols[g].eoff, nrows + 1) };
                (eoff[nrows] - eoff[0]) as usize
            } else {
                nrows
            };
            let null_mask = if col.isnull.is_null() {
                None
            } else {
                // SAFETY: `isnull` holds `nv` bool bytes.
                Some(unsafe { opt_slice(col.isnull.cast::<u8>(), nv) })
            };
            if col.kind == (SIFT_CELL_INT as i32) {
                // SAFETY: `i` holds `nv` i64 values.
                let vals = unsafe { opt_slice(col.i, nv) };
                let z = compute_zone_int(vals, null_mask, encs[c]);
                zones[c] = CSiftZone {
                    lo_bits: z.min as u64,
                    hi_bits: z.max as u64,
                    nnull: z.nnull,
                    flags: z.flags,
                };
            } else if col.kind == (SIFT_CELL_F8 as i32) {
                // SAFETY: `f` holds `nv` f64 values.
                let vals = unsafe { opt_slice(col.f, nv) };
                let z = compute_zone_f8(vals, null_mask, encs[c]);
                zones[c] = CSiftZone {
                    lo_bits: z.fmin.to_bits(),
                    hi_bits: z.fmax.to_bits(),
                    nnull: z.nnull,
                    flags: z.flags,
                };
            } else {
                let mut z = compute_zone_int(&[], None, encs[c]);
                if let Some(m) = null_mask {
                    z.nnull = m.iter().filter(|&&b| b != 0).count() as u32;
                }
                zones[c] = CSiftZone {
                    lo_bits: 0,
                    hi_bits: 0,
                    nnull: z.nnull,
                    flags: z.flags,
                };
            }
        }

        // Check `key_rows_unorderable`.
        let nsk = nsort_km.max(0) as usize;
        // SAFETY: `sort_cols` holds `nsk` entries.
        let scols = unsafe { opt_slice(sort_cols, nsk) };
        let mut broken = false;
        for &sc in scols {
            let idx = sc as usize;
            if idx >= ncols {
                continue;
            }
            let col = &cols[idx];
            if !col.tag.is_null() {
                // SAFETY: `tag` holds `nrows` bytes.
                if unsafe { opt_slice(col.tag, nrows) }.iter().any(|&t| t != 0) {
                    broken = true;
                    break;
                }
            }
            if col.kind == (SIFT_CELL_F8 as i32) && !col.f.is_null() {
                // SAFETY: `f` holds `nrows` f64 values.
                let fs = unsafe { opt_slice(col.f, nrows) };
                let ns = if col.isnull.is_null() {
                    None
                } else {
                    // SAFETY: `isnull` holds `nrows` bytes.
                    Some(unsafe { opt_slice(col.isnull.cast::<u8>(), nrows) })
                };
                if (0..nrows).any(|r| ns.is_none_or(|m| m[r] == 0) && fs[r].is_nan()) {
                    broken = true;
                    break;
                }
            }
        }

        // SAFETY: allocates zones in PG MemoryContext.
        unsafe {
            *zones_out = pg_dup_slice(&zones)?;
            *km_broken_out = broken;
        }
        if time_col > 0 && !tstrides_out.is_null() && !ntstrides_out.is_null() {
            let tc = &cols[(time_col - 1) as usize];
            // SAFETY: `i` holds `nrows` i64 timestamps.
            let vals = unsafe { opt_slice(tc.i, nrows) };
            let ns = if tc.isnull.is_null() {
                None
            } else {
                // SAFETY: `isnull` holds `nrows` bytes.
                Some(unsafe { opt_slice(tc.isnull.cast::<u8>(), nrows) })
            };
            let ts: Vec<CSiftTimeStride> = compute_time_strides(vals, ns)
                .into_iter()
                .map(|(time_min, time_max)| CSiftTimeStride { time_min, time_max })
                .collect();
            // SAFETY: allocates time strides in PG MemoryContext.
            unsafe {
                *tstrides_out = pg_dup_slice(&ts)?;
                *ntstrides_out = ts.len() as u32;
            }
        }
        Ok(())
    })
}

/// Lays out a remapped granule header, CRC32C, `tid_end`, and optional record (`remap_layout`).
///
/// Packs a `SiftDictEnc` into flat `(offsets, bytes)` arrays (`build_point_rew_dicts`).
///
/// # Safety
/// `enc` must be non-null; `off_out` and `bytes_out` writable.
pub(crate) unsafe extern "C" fn sift_rs_hyb_pack_str_dict_flat(
    enc: *const CDictEnc,
    off_out: *mut *mut u32,
    bytes_out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if enc.is_null() || off_out.is_null() || bytes_out.is_null() {
            return Err(invalid_err("null pack_str_dict_flat arg"));
        }
        // SAFETY: `enc` is non-null.
        let d = unsafe { &*enc };
        let n = d.n as usize;
        // SAFETY: `d.p` and `d.len` hold `n` entries.
        let ptrs = unsafe { opt_slice(d.p, n) };
        // SAFETY: `d.len` holds `n` entries.
        let lens = unsafe { opt_slice(d.len, n) };
        let mut entries = Vec::with_capacity(n);
        for i in 0..n {
            // SAFETY: `ptrs[i]` holds `lens[i]` bytes.
            entries.push(unsafe { opt_slice(ptrs[i].cast::<u8>(), lens[i] as usize) });
        }
        let (offs, mut bytes) = pack_str_dict_flat(&entries);
        if bytes.is_empty() {
            bytes.push(0);
        }
        // SAFETY: allocates PG-owned copies.
        let o_ptr = unsafe { pg_dup_slice(&offs)? };
        // SAFETY: allocates PG-owned byte buffer.
        let b_ptr = unsafe { pg_alloc(ptr::null_mut(), bytes.len(), false) }.cast::<u8>();
        if b_ptr.is_null() {
            return Err(oom_err());
        }
        // SAFETY: copies `bytes` into allocated buffer.
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), b_ptr, bytes.len());
            *off_out = o_ptr;
            *bytes_out = b_ptr.cast();
        }
        Ok(())
    })
}

/// Populates `dir[0..ng)`, `tix[0..ng)`, `tid_end[0..ng)` and computes emit totals (`emit_subpart`).
///
/// # Safety
/// All output arrays hold `ng` entries; `in_ngranules` holds `ngens` entries.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_hyb_emit_dir_layout(
    grans: *const CSiftHybridOutGran,
    ng: u32,
    in_ngranules: *const u32,
    ngens: c_int,
    dir_out: *mut CGranuleDesc,
    tix_out: *mut [u64; 3],
    tid_end_out: *mut u32,
    gtotal_out: *mut u64,
    nrows_out: *mut u64,
    pmin_out: *mut u64,
    pmax_out: *mut u64,
    unfrozen_out: *mut bool,
    all_concat_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if gtotal_out.is_null()
            || nrows_out.is_null()
            || pmin_out.is_null()
            || pmax_out.is_null()
            || unfrozen_out.is_null()
            || all_concat_out.is_null()
        {
            return Err(invalid_err("null emit_dir_layout out"));
        }
        let n = ng as usize;
        // SAFETY: `grans` holds `n` entries; `in_ngranules` holds `ngens` entries.
        let gs = unsafe { opt_slice(grans, n) };
        // SAFETY: `in_ngranules` holds `ngens` entries.
        let ing = unsafe { opt_slice(in_ngranules, ngens.max(0) as usize) };
        let summaries: Vec<EmitGranSummary> = gs
            .iter()
            .map(|g| EmitGranSummary {
                is_pass: g.is_pass,
                src_part: g.src_part,
                src_g: g.src_g,
                data_len: g.gd.data_len,
                nrows: u32::from(g.gd.nrows),
                flags: u32::from(g.gd.flags),
                min_xid: g.gd.min_xid,
                max_xid: g.gd.max_xid,
            })
            .collect();
        let lay = compute_emit_dir_layout(&summaries, ing);
        // SAFETY: output arrays hold `n` entries.
        let d_dst = unsafe { opt_slice_mut(dir_out, n) };
        // SAFETY: output array holds `n` entries.
        let t_dst = unsafe { opt_slice_mut(tix_out, n) };
        // SAFETY: output array holds `n` entries.
        let e_dst = unsafe { opt_slice_mut(tid_end_out, n) };
        for i in 0..n {
            let mut gd = gs[i].gd;
            gd.data_off = lay.data_offs[i];
            gd.row_base = lay.row_bases[i];
            d_dst[i] = gd;
            t_dst[i] = gs[i].tix;
            e_dst[i] = gs[i].tid_end;
        }
        // SAFETY: output scalars checked non-null above.
        unsafe {
            *gtotal_out = lay.gtotal;
            *nrows_out = lay.nrows;
            *pmin_out = lay.pmin;
            *pmax_out = lay.pmax;
            *unfrozen_out = lay.unfrozen;
            *all_concat_out = lay.all_concat;
        }
        Ok(())
    })
}
