use super::*;
use crate::f2::storage::meta::adaptive::SiftAdaptiveFilter;
use crate::f2::storage::meta::{
    daymask::sift_daymask_concat, key_marks::sift_key_marks_concat, mstats_build::merge_mstats,
    stats::sift_col_stats_merge_with_mstats,
};
use crate::storage::meta::stats::{
    SiftColStatsBuilder, sift_col_stats_ndv, sift_col_stats_set_ndv_exact, sift_ndv_add_i64,
};
use sift_abi::handles::SiftMStatsBuilder;
#[inline]
fn same_key_val(kind: i32, a: &CKeyVal, b: &CKeyVal) -> bool {
    if kind == (SIFT_CELL_STR as i32) {
        if a.len != b.len {
            return false;
        }
        if a.len == 0 {
            return true;
        }
        let sa = unsafe { sift_pg_base::guard::opt_slice(a.p, a.len as usize) };
        let sb = unsafe { sift_pg_base::guard::opt_slice(b.p, b.len as usize) };
        sa == sb
    } else if kind == (SIFT_CELL_INT as i32) {
        a.i == b.i
    } else {
        a.f.to_bits() == b.f.to_bits()
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_col_stats_granule(
    b: *mut sift_abi::handles::SiftColStatsBuilder,
    c: c_int,
    col: *const sift_abi::handles::SiftColIn,
    nrows: c_int,
    nnull: u32,
    cref: *const c_void,
    dict: *const CDictEnc,
) {
    unsafe {
        let mut builder = b.cast::<SiftColStatsBuilder>().as_mut();
        sift_f2d_col_stats_granule(builder.as_deref_mut(), c, nrows, nnull, &*cref.cast());
        if !dict.is_null() {
            return;
        }
        let mut ndv = sift_col_stats_ndv(builder, c);
        let col_ref = &*col.cast::<CColIn>();
        let kind = col_ref.kind;
        let mut last = CKeyVal { isnull: true, ..CKeyVal::default() };
        for r in 0..nrows {
            let v = sift_f2_marks_cell_val(col_ref, r);
            if v.isnull || (!last.isnull && same_key_val(kind, &last, &v)) {
                continue;
            }
            last = v;
            if kind == (SIFT_CELL_STR as i32) {
                let bytes = sift_pg_base::guard::opt_slice(v.p, v.len as usize);
                sift_f2d_ndv_add_bytes(ndv.as_deref_mut(), bytes);
            } else {
                let bits = if kind == (SIFT_CELL_INT as i32) { v.i } else { v.f.to_bits() as i64 };
                sift_ndv_add_i64(ndv.as_deref_mut(), bits);
            }
        }
    }
}
#[inline]
fn hash_bytes_inline(bytes: &[u8]) -> u64 {
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3);
    }
    crate::f2::storage::meta::mstats::mix64(h ^ (bytes.len() as u64))
}
#[inline]
fn fold_col_runs<K: Eq + Copy>(
    nulls: &[bool],
    nr: usize,
    keep_h: bool,
    hbuf: &mut [u64],
    mut key_at: impl FnMut(usize) -> K,
    mut hash_key: impl FnMut(K) -> u64,
    mut emit: impl FnMut(K, u64, u64),
) {
    let mut run_k: Option<K> = None;
    let mut run_h = 0u64;
    let mut run_len = 0u64;
    for r in 0..nr {
        if nulls.get(r).copied().unwrap_or(false) {
            continue;
        }
        let k = key_at(r);
        if run_k == Some(k) {
            if keep_h && let Some(slot) = hbuf.get_mut(r) {
                *slot = run_h;
            }
            run_len += 1;
            continue;
        }
        if let Some(prev_k) = run_k {
            emit(prev_k, run_h, run_len);
        }
        let h = hash_key(k);
        if keep_h && let Some(slot) = hbuf.get_mut(r) {
            *slot = h;
        }
        run_k = Some(k);
        run_h = h;
        run_len = 1;
    }
    if let Some(prev_k) = run_k {
        emit(prev_k, run_h, run_len);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_mstats_granule(mb: *mut SiftMStatsBuilder, cols: *const u8, nc: c_int, nrows: c_int) {
    unsafe {
        if mb.is_null() || cols.is_null() || nc <= 0 || nrows <= 0 {
            return;
        }
        let ncu = nc as usize;
        let nr = nrows as usize;
        let cols_sl = sift_pg_base::guard::opt_slice(cols.cast::<CColIn>(), ncu);
        let builder = &mut *mb.cast::<crate::f2::storage::meta::mstats_build::SiftMStatsBuilder>();
        let mut pairs: Vec<(usize, usize)> = Vec::with_capacity(SIFT_MSTATS_JOINT_MAX);
        let mut in_pair = vec![false; ncu];
        for c in 0..ncu.saturating_sub(1) {
            if pairs.len() >= SIFT_MSTATS_JOINT_MAX {
                break;
            }
            let col_c = &cols_sl[c];
            if col_c.group1 != 0 || (col_c.kind != (SIFT_CELL_INT as i32) && col_c.kind != (SIFT_CELL_STR as i32)) {
                continue;
            }
            for (d, col_d) in cols_sl.iter().enumerate().skip(c + 1) {
                if col_d.group1 == 0 && (col_d.kind == (SIFT_CELL_INT as i32) || col_d.kind == (SIFT_CELL_STR as i32)) {
                    pairs.push((c, d));
                    in_pair[c] = true;
                    in_pair[d] = true;
                    break;
                }
            }
        }
        let mut cached_hashes: Vec<Vec<u64>> = vec![Vec::new(); ncu];
        for (c, col_ref) in cols_sl.iter().enumerate() {
            let kind = col_ref.kind;
            if col_ref.group1 > 0 || (kind != (SIFT_CELL_INT as i32) && kind != (SIFT_CELL_STR as i32)) {
                continue;
            }
            let nulls = sift_pg_base::guard::opt_slice(col_ref.isnull, nr);
            let keep_h = in_pair[c];
            let mut hbuf = if keep_h { vec![0u64; nr] } else { Vec::new() };
            if kind == (SIFT_CELL_INT as i32) {
                let ivals = sift_pg_base::guard::opt_slice(col_ref.i, nr);
                fold_col_runs(
                    nulls,
                    nr,
                    keep_h,
                    &mut hbuf,
                    |r| ivals.get(r).copied().unwrap_or(0),
                    |v| crate::f2::storage::meta::mstats::mix64(v as u64),
                    |v, h, len| builder.add_int_hashed(c, v, h, len),
                );
            } else if !col_ref.dcode.is_null() && !col_ref.pdict.is_null() {
                let (dcodes, pd) = (sift_pg_base::guard::opt_slice(col_ref.dcode, nr), &*col_ref.pdict);
                let dn = pd.n as usize;
                let (pd_p, pd_len) =
                    (sift_pg_base::guard::opt_slice(pd.p, dn), sift_pg_base::guard::opt_slice(pd.len, dn));
                let mut dhash = vec![0u64; dn];
                let mut dseen = vec![false; dn];
                fold_col_runs(
                    nulls,
                    nr,
                    keep_h,
                    &mut hbuf,
                    |r| dcodes.get(r).copied().unwrap_or(0),
                    |code| {
                        let cu = code as usize;
                        if dseen.get(cu).copied().unwrap_or(false) {
                            return dhash.get(cu).copied().unwrap_or(0);
                        }
                        let bytes = sift_pg_base::guard::opt_slice(pd_p[cu].cast::<u8>(), pd_len[cu] as usize);
                        let hv = hash_bytes_inline(bytes);
                        (dhash[cu], dseen[cu]) = (hv, true);
                        hv
                    },
                    |_code, h, len| builder.add_str_hashed(c, h, len),
                );
            } else {
                let (s_sl, slen_sl) =
                    (sift_pg_base::guard::opt_slice(col_ref.s, nr), sift_pg_base::guard::opt_slice(col_ref.slen, nr));
                let mut has_run = false;
                let mut run_p: *const u8 = ptr::null();
                let mut run_slen = 0usize;
                let mut run_h = 0u64;
                let mut run_len = 0u64;
                for r in 0..nr {
                    if nulls.get(r).copied().unwrap_or(false) {
                        continue;
                    }
                    let (p, slen) = (s_sl[r].cast::<u8>(), slen_sl[r] as usize);
                    let cur_s = sift_pg_base::guard::opt_slice(p, slen);
                    if has_run && slen == run_slen {
                        let prev_s = sift_pg_base::guard::opt_slice(run_p, run_slen);
                        if cur_s == prev_s {
                            if keep_h {
                                hbuf[r] = run_h;
                            }
                            run_len += 1;
                            continue;
                        }
                    }
                    if run_len > 0 {
                        builder.add_str_hashed(c, run_h, run_len);
                    }
                    let h = hash_bytes_inline(cur_s);
                    if keep_h {
                        hbuf[r] = h;
                    }
                    (has_run, run_p, run_slen, run_h, run_len) = (true, p, slen, h, 1);
                }
                if run_len > 0 {
                    builder.add_str_hashed(c, run_h, run_len);
                }
            }
            if keep_h {
                cached_hashes[c] = hbuf;
            }
        }
        for (a, b) in pairs {
            let Some((slot, swapped)) = builder.ensure_joint_slot(a, b) else {
                continue;
            };
            let (na, nb) = (
                sift_pg_base::guard::opt_slice(cols_sl[a].isnull, nr),
                sift_pg_base::guard::opt_slice(cols_sl[b].isnull, nr),
            );
            let (Some(ha_arr), Some(hb_arr)) = (cached_hashes.get(a), cached_hashes.get(b)) else {
                continue;
            };
            for r in 0..nr {
                if na.get(r).copied().unwrap_or(false) || nb.get(r).copied().unwrap_or(false) {
                    continue;
                }
                let (ha_v, hb_v) = (ha_arr.get(r).copied().unwrap_or(0), hb_arr.get(r).copied().unwrap_or(0));
                let (ha, hb) = if swapped { (hb_v, ha_v) } else { (ha_v, hb_v) };
                builder.add_joint_slot_hash(slot, ha, hb);
            }
        }
    }
}
pub fn sift_f2_col_stats_codes(
    b: &mut sift_abi::handles::SiftColStatsBuilder,
    c: c_int,
    dict: &CDictEnc,
    seen: &[u64],
) {
    unsafe {
        let mut ndv = sift_col_stats_ndv(b.as_ptr().cast::<SiftColStatsBuilder>().as_mut(), c);
        let dn = dict.n as usize;
        let (dp, dlen) = (sift_pg_base::guard::opt_slice(dict.p, dn), sift_pg_base::guard::opt_slice(dict.len, dn));
        for (i, (&p, &len)) in dp.iter().zip(dlen).enumerate() {
            if (seen[i >> 6] & (1u64 << (i & 63))) != 0 {
                sift_f2d_ndv_add_bytes(
                    ndv.as_deref_mut(),
                    sift_pg_base::guard::opt_slice(p.cast::<u8>(), len as usize),
                );
            }
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_col_stats_finish(
    b: *mut sift_abi::handles::SiftColStatsBuilder,
    nc: c_int,
    dicts: *const *const CDictEnc,
    ng: u32,
    len: *mut u64,
) -> *mut c_void {
    unsafe {
        if !dicts.is_null() {
            for (c, &d) in sift_pg_base::guard::opt_slice(dicts, nc.max(0) as usize).iter().enumerate() {
                if d.is_null() {
                    continue;
                }
                let dr = &*d;
                let mut ndv = sift_col_stats_ndv(b.cast::<SiftColStatsBuilder>().as_mut(), c as c_int);
                let dn = dr.n as usize;
                let (dp, dlen) = (sift_pg_base::guard::opt_slice(dr.p, dn), sift_pg_base::guard::opt_slice(dr.len, dn));
                for (&p, &l) in dp.iter().zip(dlen) {
                    sift_f2d_ndv_add_bytes(
                        ndv.as_deref_mut(),
                        sift_pg_base::guard::opt_slice(p.cast::<u8>(), l as usize),
                    );
                }
                sift_col_stats_set_ndv_exact(b.cast::<SiftColStatsBuilder>().as_mut(), c as c_int, dr.n);
            }
        }
        let bytes = sift_pg_base::pg::PgBox::from_raw(b.cast())
            .and_then(|builder| crate::storage::meta::stats::sift_col_stats_finish(builder, ng));
        let Some(bytes) = bytes else {
            sift_pg_base::guard::write_opt(len, 0);
            return ptr::null_mut();
        };
        sift_pg_base::guard::write_opt(len, bytes.len() as u64);
        bytes.leak().as_mut_ptr().cast()
    }
}
pub fn sift_rs_part_col_stats(
    rel: &sift_abi::HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    cs: &mut crate::f2::storage::meta::stats::SiftColStatsC,
) -> Result<bool, sift_host::SiftError> {
    let part_ptr = ptr::from_ref(part);
    unsafe {
        let reader = sift_pg_col::host::types::PartReader::borrow(rel, part_ptr)?;
        let Some(bytes) = sift_f2d_part_read_sec_try(reader, SEC_COL_STATS)? else { return Ok(false) };
        let hdr = part.hdr();
        *cs = crate::storage::meta::stats::sift_col_stats_open(&bytes, hdr.ncols, hdr.ngranules)
            .map_err(|msg| corrupt_err(format!("{}.", msg.to_string_lossy())))?;
        let _ = bytes.into_raw();
        Ok(true)
    }
}
pub fn sift_rs_f2_marks_join(
    rel: &sift_abi::HostRel,
    src: &[&sift_pg_col::host::types::CSiftPart],
    secs: &mut [CCrcSecInput],
    nsec: &mut c_int,
    ext_flags: &mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nu = src.len();
        let read_all_blobs = |tag: u16| -> Result<_, sift_host::SiftError> {
            let mut owners = Vec::with_capacity(nu);
            for &p in src {
                let reader = sift_pg_col::host::types::PartReader::borrow(rel, p)?;
                if let Some(bytes) = sift_f2d_part_read_sec_try(reader, tag)? {
                    owners.push(bytes);
                }
            }
            Ok(owners)
        };
        let mergeable = read_all_blobs(SEC_MERGEABLE_STATS)?;
        let mblobs: Vec<&[u8]> = mergeable.iter().map(|b| &**b).collect();
        if mblobs.len() == nu
            && let Some(bytes) = merge_mstats(&mblobs)
        {
            sift_part_add_section(secs, nsec, CCrcSecInput::optional(SEC_MERGEABLE_STATS, bytes.leak()));
        }
        let specs = [
            (SEC_KEY_MARKS, SIFT_PART_EXT_KEY_MARKS),
            (SEC_COL_STATS, SIFT_PART_EXT_COL_STATS),
            (SEC_TIME_DAYMASK, 0u8),
        ];
        for (tag, flag) in specs {
            let sections = read_all_blobs(tag)?;
            if sections.len() == nu && nu > 0 {
                let blobs: Vec<&[u8]> = sections.iter().map(|b| &**b).collect();
                let joined = match tag {
                    SEC_KEY_MARKS => Some(sift_key_marks_concat(&blobs)?),
                    SEC_COL_STATS => sift_col_stats_merge_with_mstats(&blobs, &mblobs),
                    SEC_TIME_DAYMASK => Some(sift_daymask_concat(&blobs)?),
                    _ => None,
                };
                if let Some(bytes) = joined {
                    sift_part_add_section(secs, nsec, CCrcSecInput::optional(tag, bytes.leak()));
                    *ext_flags |= flag;
                }
            }
        }
        Ok(())
    }
}
pub fn sift_f2_seed_filter(
    rel: &sift_abi::HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    d: &crate::f2::storage::abi::base::CPartDesc,
    preds: &[CColPred],
    af: &mut SiftAdaptiveFilter,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result_on(Some(rel), || {
            sift_f2d_seed_filter_apply_try(rel, part, &*ptr::from_ref(d).cast(), preds, af)
        })
    };
}
