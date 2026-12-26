//! C-ABI FFI exports for `SEC_MERGEABLE_STATS` (`src/col/f2/mstats.h`) builder
//! and multi-part merger, part 2 of 2 (with `mstats.rs`).

use core::ffi::c_void;
use core::ptr;

use sift_sketches::kll::{KLL_K_DEFAULT, Kll};

use crate::f2::storage::common::host_palloc;
use crate::f2::storage::meta::mstats::{
    SIFT_MCOL_HAS_HIST, SIFT_MCOL_HAS_MCV, SIFT_MCOL_HAS_NDV, SIFT_MCOL_HIST_REST,
    SIFT_MCOL_IS_HASH, SIFT_MCOL_NDV_EXACT, SIFT_MSTATS_HIST_BINS, SIFT_MSTATS_JOINT_MAX,
    SIFT_MSTATS_MAGIC, SIFT_MSTATS_MCV_MAX, SIFT_MSTATS_NDV_REGS, SIFT_MSTATS_VERSION, SiftMStatsC,
    SiftMStatsCol, SiftMStatsHdr, SiftMStatsHistSrc, SiftMStatsJoint, SiftMStatsMcv, SiftMStatsNdv,
    mix64, sift_mstats_col_get, sift_mstats_col_hist, sift_mstats_col_mcvs, sift_mstats_col_ndv,
    sift_mstats_hash_bytes, sift_mstats_hash_i64, sift_mstats_hist_src, sift_mstats_joint_get,
    sift_mstats_joint_ndv, sift_mstats_merge_hists, sift_mstats_ndv_add_hash,
    sift_mstats_ndv_estimate, sift_mstats_ndv_merge, sift_mstats_open,
};

pub use sift_pg_col::host::types::SiftMStatsBuilder;
use sift_pg_col::host::types::{MColAcc, MJointAcc, SS_CAP, SS_HT_LEN, SsSlot, ss_add};

/// # Safety
/// Allocates an opaque `SiftMStatsBuilder` (freed by `sift_mstats_finish` or `sift_mstats_free`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mstats_begin(ncols: u16) -> *mut SiftMStatsBuilder {
    let mut cols = Vec::with_capacity(usize::from(ncols));
    for c in 0..usize::from(ncols) {
        let hist = Kll::with_seed(KLL_K_DEFAULT, c as u64).unwrap_or_default();
        cols.push(MColAcc {
            ndv: SiftMStatsNdv::zeroed(),
            ss: [SsSlot::default(); SS_CAP],
            ss_ht: [0u8; SS_HT_LEN],
            ss_min_val: 0,
            ss_min_cursor: 0,
            n_ss: 0,
            hist,
            min_i64: i64::MAX,
            max_i64: i64::MIN,
            nonnull: 0,
            exact_ndv: 0,
            is_int: false,
            is_str: false,
            exact: false,
        });
    }
    Box::into_raw(Box::new(SiftMStatsBuilder {
        ncols,
        njoints: 0,
        col: cols,
        joints: [MJointAcc::default(); SIFT_MSTATS_JOINT_MAX],
    }))
}

/// # Safety
/// `b` must be null or returned by `sift_mstats_begin` and not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mstats_free(b: *mut SiftMStatsBuilder) {
    if !b.is_null() {
        // SAFETY: `b` was created by `Box::into_raw` in `sift_mstats_begin`.
        drop(unsafe { Box::from_raw(b) });
    }
}

fn col_acc_mut(b: &mut SiftMStatsBuilder, c: i32, repeat: u64) -> Option<&mut MColAcc> {
    if c < 0 || repeat == 0 {
        return None;
    }
    b.col.get_mut(c as usize)
}

/// # Safety
/// `b` must be null or valid `SiftMStatsBuilder`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mstats_add_int(
    b: *mut SiftMStatsBuilder,
    c: i32,
    v: i64,
    repeat: u64,
) {
    // SAFETY: `b` is null or valid for the duration of this call.
    let Some(br) = (unsafe { b.as_mut() }) else {
        return;
    };
    let Some(a) = col_acc_mut(br, c, repeat) else {
        return;
    };
    a.is_int = true;
    a.nonnull += repeat;
    a.min_i64 = a.min_i64.min(v);
    a.max_i64 = a.max_i64.max(v);
    // SAFETY: `a.ndv` is valid.
    unsafe { sift_mstats_ndv_add_hash(&mut a.ndv, sift_mstats_hash_i64(v)) };
    ss_add(a, v as u64, repeat);
    for _ in 0..repeat {
        a.hist.add_f64(v as f64);
    }
}

/// # Safety
/// `b` must be null or valid; `p` must be readable for `len` bytes when `len > 0`.
pub unsafe fn sift_mstats_add_str(
    b: *mut SiftMStatsBuilder,
    c: i32,
    p: *const c_void,
    len: u32,
    repeat: u64,
) {
    // SAFETY: `b` is null or valid for the duration of this call.
    let Some(br) = (unsafe { b.as_mut() }) else {
        return;
    };
    let Some(a) = col_acc_mut(br, c, repeat) else {
        return;
    };
    a.is_str = true;
    a.nonnull += repeat;
    // SAFETY: `p` is readable for `len` bytes.
    let h = unsafe { sift_mstats_hash_bytes(p, len) };
    // SAFETY: `a.ndv` is valid.
    unsafe { sift_mstats_ndv_add_hash(&mut a.ndv, h) };
    ss_add(a, h, repeat);
}

/// # Safety
/// `b` must be null or valid `SiftMStatsBuilder`.
pub unsafe fn sift_mstats_add_joint_hashes(
    b: *mut SiftMStatsBuilder,
    mut col_a: i32,
    mut col_b: i32,
    mut ha: u64,
    mut hb: u64,
) {
    if b.is_null() || col_a < 0 || col_b < 0 || col_a == col_b {
        return;
    }
    // SAFETY: `b` is valid.
    let br = unsafe { &mut *b };
    if col_a >= i32::from(br.ncols) || col_b >= i32::from(br.ncols) {
        return;
    }
    if col_a > col_b {
        core::mem::swap(&mut col_a, &mut col_b);
        core::mem::swap(&mut ha, &mut hb);
    }
    let ca = col_a as u16;
    let cb = col_b as u16;
    let mut slot = None;
    for j in 0..usize::from(br.njoints) {
        if br.joints[j].col_a == ca && br.joints[j].col_b == cb {
            slot = Some(j);
            break;
        }
    }
    let j = match slot {
        Some(idx) => idx,
        None => {
            if usize::from(br.njoints) >= SIFT_MSTATS_JOINT_MAX {
                return;
            }
            let idx = usize::from(br.njoints);
            br.njoints += 1;
            br.joints[idx].col_a = ca;
            br.joints[idx].col_b = cb;
            br.joints[idx].active = true;
            idx
        }
    };
    let combined = mix64(ha ^ hb.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    // SAFETY: `br.joints[j].ndv` is valid.
    unsafe { sift_mstats_ndv_add_hash(&mut br.joints[j].ndv, combined) };
}

/// # Safety
/// `b` must be null or valid `SiftMStatsBuilder`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mstats_set_ndv_exact(b: *mut SiftMStatsBuilder, c: i32, ndv: u32) {
    if b.is_null() || c < 0 {
        return;
    }
    // SAFETY: `b` is valid.
    let br = unsafe { &mut *b };
    let idx = c as usize;
    if idx < usize::from(br.ncols) {
        br.col[idx].exact = true;
        br.col[idx].exact_ndv = ndv;
    }
}

fn rest_fences(
    a: &MColAcc,
    mcvs: &[SiftMStatsMcv],
    out: &mut [i64; SIFT_MSTATS_HIST_BINS + 1],
) -> bool {
    let mut vals = [0.0f64; SIFT_MSTATS_MCV_MAX];
    for (i, m) in mcvs.iter().enumerate() {
        vals[i] = (m.val_or_hash as i64) as f64;
    }
    let mut ps = [0.0f64; SIFT_MSTATS_HIST_BINS + 1];
    for (i, p) in ps.iter_mut().enumerate() {
        *p = (i as f64) / (SIFT_MSTATS_HIST_BINS as f64);
    }
    let Ok(q) = a.hist.quantiles_without(&vals[..mcvs.len()], &ps) else {
        return false;
    };
    out[0] = if q[0] <= (a.min_i64 as f64) {
        a.min_i64
    } else {
        q[0] as i64
    };
    out[SIFT_MSTATS_HIST_BINS] = if q[SIFT_MSTATS_HIST_BINS] >= (a.max_i64 as f64) {
        a.max_i64
    } else {
        q[SIFT_MSTATS_HIST_BINS] as i64
    };
    for i in 1..SIFT_MSTATS_HIST_BINS {
        let clamped = if q[i] >= (out[SIFT_MSTATS_HIST_BINS] as f64) {
            out[SIFT_MSTATS_HIST_BINS]
        } else {
            q[i] as i64
        };
        out[i] = out[i - 1].max(clamped);
    }
    true
}

fn sort_mcvs_desc(m: &mut [SiftMStatsMcv]) {
    m.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.val_or_hash.cmp(&b.val_or_hash))
    });
}

#[allow(clippy::too_many_arguments)]
unsafe fn assemble_mstats(
    nc: u16,
    ng: u32,
    nj: u16,
    total_rows: u64,
    total_bytes: usize,
    cols: &[SiftMStatsCol],
    joints: &[SiftMStatsJoint],
    col_ndvs: &[SiftMStatsNdv],
    col_mcvs: &[Vec<SiftMStatsMcv>],
    col_hists: &[[i64; SIFT_MSTATS_HIST_BINS + 1]],
    joint_ndvs: &[SiftMStatsNdv],
) -> *mut u8 {
    // SAFETY: allocates output buffer in `CurrentMemoryContext`.
    let out = unsafe { host_palloc(total_bytes, true) };
    if out.is_null() {
        return ptr::null_mut();
    }
    let hdr = SiftMStatsHdr {
        magic: SIFT_MSTATS_MAGIC,
        version: SIFT_MSTATS_VERSION,
        ncols: nc,
        ngranules: ng,
        njoints: nj,
        flags: 0,
        total_rows,
    };
    // SAFETY: all offsets were computed strictly within `total_bytes`.
    unsafe {
        ptr::write_unaligned(out.cast::<SiftMStatsHdr>(), hdr);
        let mut at = core::mem::size_of::<SiftMStatsHdr>();
        for mc in cols {
            ptr::write_unaligned(out.add(at).cast::<SiftMStatsCol>(), *mc);
            at += core::mem::size_of::<SiftMStatsCol>();
        }
        for mj in joints {
            ptr::write_unaligned(out.add(at).cast::<SiftMStatsJoint>(), *mj);
            at += core::mem::size_of::<SiftMStatsJoint>();
        }
        for (c, mc) in cols.iter().enumerate() {
            if (mc.flags & SIFT_MCOL_HAS_NDV) != 0 {
                ptr::copy_nonoverlapping(
                    col_ndvs[c].reg.as_ptr(),
                    out.add(mc.ndv_off as usize),
                    SIFT_MSTATS_NDV_REGS,
                );
            }
            if (mc.flags & SIFT_MCOL_HAS_MCV) != 0 {
                let mut moff = mc.mcv_off as usize;
                for mcv in &col_mcvs[c] {
                    ptr::write_unaligned(out.add(moff).cast::<SiftMStatsMcv>(), *mcv);
                    moff += core::mem::size_of::<SiftMStatsMcv>();
                }
            }
            if (mc.flags & SIFT_MCOL_HAS_HIST) != 0 {
                ptr::copy_nonoverlapping(
                    col_hists[c].as_ptr().cast::<u8>(),
                    out.add(mc.hist_off as usize),
                    (usize::from(mc.n_hist) + 1) * 8,
                );
            }
        }
        for (j, mj) in joints.iter().enumerate() {
            ptr::copy_nonoverlapping(
                joint_ndvs[j].reg.as_ptr(),
                out.add(mj.ndv_off as usize),
                SIFT_MSTATS_NDV_REGS,
            );
        }
    }
    out
}

/// # Safety
/// `b` must be valid (consumed and freed); `len` must be valid writable storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mstats_finish(
    b: *mut SiftMStatsBuilder,
    ngranules: u32,
    total_rows: u64,
    len: *mut u64,
) -> *mut c_void {
    if b.is_null() {
        if !len.is_null() {
            // SAFETY: `len` is valid writable u64.
            unsafe { *len = 0 };
        }
        return ptr::null_mut();
    }
    // SAFETY: takes ownership of `b` allocated by `sift_mstats_begin`.
    let br = unsafe { Box::from_raw(b) };
    let nc = usize::from(br.ncols);
    let nj = usize::from(br.njoints);
    let mut cols = vec![SiftMStatsCol::default(); nc];
    let mut col_ndvs = Vec::with_capacity(nc);
    let mut col_mcvs = vec![Vec::new(); nc];
    let mut col_hists = vec![[0i64; SIFT_MSTATS_HIST_BINS + 1]; nc];
    let mut joints = vec![SiftMStatsJoint::default(); nj];
    let mut joint_ndvs = Vec::with_capacity(nj);

    let mut off = core::mem::size_of::<SiftMStatsHdr>()
        + nc * core::mem::size_of::<SiftMStatsCol>()
        + nj * core::mem::size_of::<SiftMStatsJoint>();

    for c in 0..nc {
        let a = &br.col[c];
        let mc = &mut cols[c];
        let ndv = if a.exact {
            u64::from(a.exact_ndv)
        } else {
            // SAFETY: `a.ndv` is valid.
            unsafe { sift_mstats_ndv_estimate(&a.ndv) }
        };
        mc.nonnull_rows = a.nonnull;
        mc.est_ndv = ndv
            .max(if a.nonnull > 0 { 1 } else { 0 })
            .min(a.nonnull.min(u64::from(u32::MAX))) as u32;
        if a.is_str && !a.is_int {
            mc.flags |= SIFT_MCOL_IS_HASH;
        }
        if a.exact {
            mc.flags |= SIFT_MCOL_NDV_EXACT;
        }
        if a.nonnull > 0 {
            mc.flags |= SIFT_MCOL_HAS_NDV;
            mc.ndv_off = off as u32;
            off += SIFT_MSTATS_NDV_REGS;
        }
        if a.n_ss > 0 && a.nonnull > 0 {
            let mut tmp = Vec::with_capacity(a.n_ss);
            for slot in &a.ss[..a.n_ss] {
                let guar = slot.count.saturating_sub(slot.err);
                if slot.err > 0 && (guar <= 1 || guar * 2 < slot.count) {
                    continue;
                }
                tmp.push(SiftMStatsMcv {
                    val_or_hash: slot.val,
                    count: if slot.err > 0 { guar } else { slot.count },
                });
            }
            if !tmp.is_empty() {
                sort_mcvs_desc(&mut tmp);
                let mut keep = tmp.len().min(SIFT_MSTATS_MCV_MAX);
                while keep > 0 && a.n_ss > SIFT_MSTATS_MCV_MAX && tmp[keep - 1].count <= 1 {
                    keep -= 1;
                }
                if keep > 0 {
                    mc.flags |= SIFT_MCOL_HAS_MCV;
                    mc.n_mcv = keep as u8;
                    mc.mcv_off = off as u32;
                    tmp.truncate(keep);
                    col_mcvs[c] = tmp;
                    off += keep * core::mem::size_of::<SiftMStatsMcv>();
                }
            }
        }
        if a.is_int && a.hist.count() > 0 && rest_fences(a, &col_mcvs[c], &mut col_hists[c]) {
            mc.flags |= SIFT_MCOL_HAS_HIST | SIFT_MCOL_HIST_REST;
            mc.n_hist = SIFT_MSTATS_HIST_BINS as u8;
            mc.hist_off = off as u32;
            off += (SIFT_MSTATS_HIST_BINS + 1) * 8;
        }
        col_ndvs.push(a.ndv);
    }

    for (j, slot) in joints.iter_mut().enumerate().take(nj) {
        // SAFETY: `br.joints[j].ndv` is valid.
        let jndv = unsafe { sift_mstats_ndv_estimate(&br.joints[j].ndv) };
        *slot = SiftMStatsJoint {
            col_a: br.joints[j].col_a,
            col_b: br.joints[j].col_b,
            est_ndv: jndv.min(u64::from(u32::MAX)) as u32,
            ndv_off: off as u32,
            pad: 0,
        };
        off += SIFT_MSTATS_NDV_REGS;
        joint_ndvs.push(br.joints[j].ndv);
    }

    // SAFETY: writes assembled mstats section into `CurrentMemoryContext`.
    let out = unsafe {
        assemble_mstats(
            br.ncols,
            ngranules,
            br.njoints,
            total_rows,
            off,
            &cols,
            &joints,
            &col_ndvs,
            &col_mcvs,
            &col_hists,
            &joint_ndvs,
        )
    };
    if !len.is_null() {
        // SAFETY: `len` is valid writable u64.
        unsafe { *len = off as u64 };
    }
    out.cast()
}

/// # Safety
/// `blobs` and `lens` must hold `n` valid entries; `len` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mstats_merge(
    blobs: *const *const c_void,
    lens: *const u64,
    n: i32,
    len: *mut u64,
) -> *mut c_void {
    // SAFETY: `blobs` and `lens` hold `n` valid entries when `n > 0`.
    let Some(raw_blobs) = (unsafe {
        crate::f2::storage::common::collect_c_blobs(
            blobs,
            lens,
            n,
            core::mem::size_of::<SiftMStatsHdr>(),
        )
    }) else {
        return ptr::null_mut();
    };
    let count = raw_blobs.len();
    // SAFETY: `raw_blobs[0]` has at least `SiftMStatsHdr` bytes.
    let first = unsafe { ptr::read_unaligned(raw_blobs[0].as_ptr().cast::<SiftMStatsHdr>()) };
    let nc = usize::from(first.ncols);
    let mut ms = vec![SiftMStatsC::zeroed(); count];
    let mut ng = 0u32;
    let mut total_rows = 0u64;
    for (raw, slot) in raw_blobs.iter().zip(ms.iter_mut()) {
        // SAFETY: validates `raw` bytes.
        let err = unsafe {
            sift_mstats_open(raw.as_ptr().cast(), raw.len() as u64, first.ncols, 0, slot)
        };
        if !err.is_null() {
            return ptr::null_mut();
        }
        ng = ng.wrapping_add(slot.hdr.ngranules);
        total_rows += slot.hdr.total_rows;
    }

    let mut joints: Vec<SiftMStatsJoint> = Vec::new();
    let mut joint_ndvs: Vec<SiftMStatsNdv> = Vec::new();
    for msi in &ms {
        for j in 0..usize::from(msi.hdr.njoints) {
            // SAFETY: `msi` is valid and `j < njoints`.
            let mj = unsafe { sift_mstats_joint_get(msi, j as i32) };
            let mut jndv = SiftMStatsNdv::zeroed();
            // SAFETY: `msi` is valid.
            if !unsafe { sift_mstats_joint_ndv(msi, j as i32, &mut jndv) } {
                continue;
            }
            let slot = joints
                .iter()
                .position(|e| e.col_a == mj.col_a && e.col_b == mj.col_b);
            let idx = match slot {
                Some(k) => k,
                None => {
                    if joints.len() >= SIFT_MSTATS_JOINT_MAX {
                        continue;
                    }
                    joints.push(SiftMStatsJoint {
                        col_a: mj.col_a,
                        col_b: mj.col_b,
                        est_ndv: 0,
                        ndv_off: 0,
                        pad: 0,
                    });
                    joint_ndvs.push(SiftMStatsNdv::zeroed());
                    joints.len() - 1
                }
            };
            // SAFETY: valid references.
            unsafe { sift_mstats_ndv_merge(&mut joint_ndvs[idx], &jndv) };
        }
    }

    let mut off = core::mem::size_of::<SiftMStatsHdr>()
        + nc * core::mem::size_of::<SiftMStatsCol>()
        + joints.len() * core::mem::size_of::<SiftMStatsJoint>();
    let mut cols = vec![SiftMStatsCol::default(); nc];
    let mut col_ndvs = vec![SiftMStatsNdv::zeroed(); nc];
    let mut col_mcvs = vec![Vec::new(); nc];
    let mut col_hists = vec![[0i64; SIFT_MSTATS_HIST_BINS + 1]; nc];

    for c in 0..nc {
        let mut has_ndv = false;
        let mut is_hash = false;
        let mut nonnull = 0u64;
        let mut acc_mcv: Vec<SiftMStatsMcv> = Vec::new();
        let mut hf_storage = vec![[0i64; SIFT_MSTATS_HIST_BINS + 1]; count];
        let mut pm_storage = vec![[SiftMStatsMcv::default(); SIFT_MSTATS_MCV_MAX]; count];
        let mut hist_meta: Vec<(usize, SiftMStatsCol, i32, i32)> = Vec::new();

        for (i, msi) in ms.iter().enumerate() {
            // SAFETY: `msi` is valid and `c < ncols`.
            let mc = unsafe { sift_mstats_col_get(msi, c as i32) };
            nonnull += mc.nonnull_rows;
            if (mc.flags & SIFT_MCOL_IS_HASH) != 0 {
                is_hash = true;
            }
            let mut ndv = SiftMStatsNdv::zeroed();
            // SAFETY: `msi` is valid.
            if unsafe { sift_mstats_col_ndv(msi, c as i32, &mut ndv) } {
                // SAFETY: valid references.
                unsafe { sift_mstats_ndv_merge(&mut col_ndvs[c], &ndv) };
                has_ndv = true;
            }
            // SAFETY: `pm_storage[i]` has `SIFT_MSTATS_MCV_MAX` entries.
            let nm = unsafe {
                sift_mstats_col_mcvs(
                    msi,
                    c as i32,
                    pm_storage[i].as_mut_ptr(),
                    SIFT_MSTATS_MCV_MAX as i32,
                )
            };
            for &item in pm_storage[i].iter().take(nm as usize) {
                if let Some(ex) = acc_mcv
                    .iter_mut()
                    .find(|e| e.val_or_hash == item.val_or_hash)
                {
                    ex.count += item.count;
                } else if acc_mcv.len() < SS_CAP * 2 {
                    acc_mcv.push(item);
                }
            }
            // SAFETY: `hf_storage[i]` has `SIFT_MSTATS_HIST_BINS + 1` i64s.
            let nb = unsafe { sift_mstats_col_hist(msi, c as i32, hf_storage[i].as_mut_ptr()) };
            if nb > 0 && mc.nonnull_rows > 0 {
                hist_meta.push((i, mc, nb, nm));
            }
        }

        let hs: Vec<SiftMStatsHistSrc> = hist_meta
            .iter()
            .map(|&(i, mc, nb, nm)| {
                // SAFETY: `hf_storage[i]` and `pm_storage[i]` outlive `hs`.
                unsafe {
                    sift_mstats_hist_src(
                        &mc,
                        hf_storage[i].as_ptr(),
                        nb,
                        pm_storage[i].as_ptr(),
                        nm,
                        1.0,
                    )
                }
            })
            .collect();

        cols[c].nonnull_rows = nonnull;
        if is_hash {
            cols[c].flags |= SIFT_MCOL_IS_HASH;
        }
        if has_ndv {
            // SAFETY: `col_ndvs[c]` is valid.
            let est = unsafe { sift_mstats_ndv_estimate(&col_ndvs[c]) };
            cols[c].flags |= SIFT_MCOL_HAS_NDV;
            cols[c].est_ndv = est
                .max(if nonnull > 0 { 1 } else { 0 })
                .min(nonnull.min(u64::from(u32::MAX))) as u32;
            cols[c].ndv_off = off as u32;
            off += SIFT_MSTATS_NDV_REGS;
        }
        let mut kept = [0u64; SIFT_MSTATS_MCV_MAX];
        let mut keep = 0usize;
        if !acc_mcv.is_empty() {
            sort_mcvs_desc(&mut acc_mcv);
            keep = acc_mcv.len().min(SIFT_MSTATS_MCV_MAX);
            acc_mcv.truncate(keep);
            for (k, m) in acc_mcv.iter().enumerate() {
                kept[k] = m.val_or_hash;
            }
            cols[c].flags |= SIFT_MCOL_HAS_MCV;
            cols[c].n_mcv = keep as u8;
            cols[c].mcv_off = off as u32;
            col_mcvs[c] = acc_mcv;
            off += keep * core::mem::size_of::<SiftMStatsMcv>();
        }
        let mut rest = false;
        let merged_ok = if hs.is_empty() {
            false
        } else {
            // SAFETY: `hs`, `kept`, and `col_hists[c]` are valid.
            unsafe {
                sift_mstats_merge_hists(
                    hs.as_ptr(),
                    hs.len() as i32,
                    kept.as_ptr(),
                    keep as i32,
                    col_hists[c].as_mut_ptr(),
                    &mut rest,
                )
            }
        };
        if merged_ok {
            cols[c].flags |= SIFT_MCOL_HAS_HIST | if rest { SIFT_MCOL_HIST_REST } else { 0 };
            cols[c].n_hist = SIFT_MSTATS_HIST_BINS as u8;
            cols[c].hist_off = off as u32;
            off += (SIFT_MSTATS_HIST_BINS + 1) * 8;
        }
    }

    for j in 0..joints.len() {
        // SAFETY: `joint_ndvs[j]` is valid.
        joints[j].est_ndv =
            unsafe { sift_mstats_ndv_estimate(&joint_ndvs[j]) }.min(u64::from(u32::MAX)) as u32;
        joints[j].ndv_off = off as u32;
        off += SIFT_MSTATS_NDV_REGS;
    }

    // SAFETY: allocates output buffer in `CurrentMemoryContext`.
    let out = unsafe {
        assemble_mstats(
            first.ncols,
            ng,
            joints.len() as u16,
            total_rows,
            off,
            &cols,
            &joints,
            &col_ndvs,
            &col_mcvs,
            &col_hists,
            &joint_ndvs,
        )
    };
    if !len.is_null() {
        // SAFETY: `len` is valid writable u64.
        unsafe { *len = off as u64 };
    }
    out.cast()
}
