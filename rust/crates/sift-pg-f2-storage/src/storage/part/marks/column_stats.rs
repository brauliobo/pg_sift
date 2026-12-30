use super::*;
use crate::f2::storage::meta::{
    daymask::sift_daymask_concat, key_marks::sift_key_marks_concat,
    mstats_build::sift_mstats_merge, stats::sift_col_stats_merge_with_mstats,
};
use sift_abi::handles::SiftMStatsBuilder;
use sift_pg_base::pg::frame::pg_result;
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
        let ndv = sift_f2d_col_stats_ndv(b.cast(), c);
        sift_f2d_col_stats_granule(b.cast(), c, nrows, nnull, cref.cast());
        if !dict.is_null() {
            return;
        }
        let kind = (*col.cast::<CColIn>()).kind;
        let mut last = CKeyVal {
            isnull: true,
            ..CKeyVal::default()
        };
        for r in 0..nrows {
            let v = sift_f2_marks_cell_val(col.cast(), r);
            if v.isnull || (!last.isnull && same_key_val(kind, &last, &v)) {
                continue;
            }
            last = v;
            if kind == (SIFT_CELL_STR as i32) {
                sift_f2d_ndv_add_bytes(ndv, v.p, v.len);
            } else {
                let bits = if kind == (SIFT_CELL_INT as i32) {
                    v.i
                } else {
                    v.f.to_bits() as i64
                };
                sift_f2d_ndv_add_i64(ndv, bits);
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
fn col_is_null(col: &CColIn, r: usize) -> bool {
    !col.isnull.is_null() && unsafe { *col.isnull.add(r) }
}
#[inline]
fn fold_col_runs<K: Eq + Copy>(
    col_ref: &CColIn,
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
        if col_is_null(col_ref, r) {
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
pub unsafe extern "C" fn sift_f2_mstats_granule(
    mb: *mut SiftMStatsBuilder,
    cols: *const u8,
    nc: c_int,
    nrows: c_int,
) {
    unsafe {
        if mb.is_null() || cols.is_null() || nc <= 0 || nrows <= 0 {
            return;
        }
        let ncu = nc as usize;
        let nr = nrows as usize;
        let cols_p = cols.cast::<CColIn>();
        let builder = &mut *mb.cast::<crate::f2::storage::meta::mstats_build::SiftMStatsBuilder>();
        let mut pairs: Vec<(usize, usize)> = Vec::with_capacity(SIFT_MSTATS_JOINT_MAX);
        let mut in_pair = vec![false; ncu];
        for c in 0..ncu.saturating_sub(1) {
            if pairs.len() >= SIFT_MSTATS_JOINT_MAX {
                break;
            }
            let col_c = &*cols_p.add(c);
            if col_c.group1 != 0
                || (col_c.kind != (SIFT_CELL_INT as i32) && col_c.kind != (SIFT_CELL_STR as i32))
            {
                continue;
            }
            for d in (c + 1)..ncu {
                let col_d = &*cols_p.add(d);
                if col_d.group1 == 0
                    && (col_d.kind == (SIFT_CELL_INT as i32)
                        || col_d.kind == (SIFT_CELL_STR as i32))
                {
                    pairs.push((c, d));
                    if let Some(p) = in_pair.get_mut(c) {
                        *p = true;
                    }
                    if let Some(p) = in_pair.get_mut(d) {
                        *p = true;
                    }
                    break;
                }
            }
        }
        let mut cached_hashes: Vec<Vec<u64>> = vec![Vec::new(); ncu];
        for (c, col_ref) in sift_pg_base::guard::opt_slice(cols_p, ncu)
            .iter()
            .enumerate()
        {
            let kind = col_ref.kind;
            if col_ref.group1 > 0
                || (kind != (SIFT_CELL_INT as i32) && kind != (SIFT_CELL_STR as i32))
            {
                continue;
            }
            let keep_h = in_pair.get(c).copied().unwrap_or(false);
            let mut hbuf = if keep_h { vec![0u64; nr] } else { Vec::new() };
            if kind == (SIFT_CELL_INT as i32) {
                let ivals = sift_pg_base::guard::opt_slice(col_ref.i, nr);
                fold_col_runs(
                    col_ref,
                    nr,
                    keep_h,
                    &mut hbuf,
                    |r| ivals.get(r).copied().unwrap_or(0),
                    |v| crate::f2::storage::meta::mstats::mix64(v as u64),
                    |v, h, len| builder.add_int_hashed(c, v, h, len),
                );
            } else if !col_ref.dcode.is_null() && !col_ref.pdict.is_null() {
                let (dcodes, pd) = (
                    sift_pg_base::guard::opt_slice(col_ref.dcode, nr),
                    &*col_ref.pdict,
                );
                let dn = pd.n as usize;
                let mut dhash = vec![0u64; dn];
                let mut dseen = vec![false; dn];
                fold_col_runs(
                    col_ref,
                    nr,
                    keep_h,
                    &mut hbuf,
                    |r| dcodes.get(r).copied().unwrap_or(0),
                    |code| {
                        let cu = code as usize;
                        if dseen.get(cu).copied().unwrap_or(false) {
                            return dhash.get(cu).copied().unwrap_or(0);
                        }
                        let (p, len) = (*pd.p.add(cu), *pd.len.add(cu) as usize);
                        let bytes = sift_pg_base::guard::opt_slice(p.cast::<u8>(), len);
                        let hv = hash_bytes_inline(bytes);
                        if let Some(dh) = dhash.get_mut(cu) {
                            *dh = hv;
                        }
                        if let Some(ds) = dseen.get_mut(cu) {
                            *ds = true;
                        }
                        hv
                    },
                    |_code, h, len| builder.add_str_hashed(c, h, len),
                );
            } else {
                let mut has_run = false;
                let mut run_p: *const u8 = ptr::null();
                let mut run_slen = 0usize;
                let mut run_h = 0u64;
                let mut run_len = 0u64;
                for r in 0..nr {
                    if col_is_null(col_ref, r) {
                        continue;
                    }
                    let (p, slen) = (
                        (*col_ref.s.add(r)).cast::<u8>(),
                        *col_ref.slen.add(r) as usize,
                    );
                    let cur_s = sift_pg_base::guard::opt_slice(p, slen);
                    if has_run && slen == run_slen {
                        let prev_s = sift_pg_base::guard::opt_slice(run_p, run_slen);
                        if cur_s == prev_s {
                            if keep_h && let Some(slot) = hbuf.get_mut(r) {
                                *slot = run_h;
                            }
                            run_len += 1;
                            continue;
                        }
                    }
                    if run_len > 0 {
                        builder.add_str_hashed(c, run_h, run_len);
                    }
                    let h = hash_bytes_inline(cur_s);
                    if keep_h && let Some(slot) = hbuf.get_mut(r) {
                        *slot = h;
                    }
                    has_run = true;
                    run_p = p;
                    run_slen = slen;
                    run_h = h;
                    run_len = 1;
                }
                if run_len > 0 {
                    builder.add_str_hashed(c, run_h, run_len);
                }
            }
            if keep_h && let Some(slot) = cached_hashes.get_mut(c) {
                *slot = hbuf;
            }
        }
        for (a, b) in pairs {
            let Some((slot, swapped)) = builder.ensure_joint_slot(a, b) else {
                continue;
            };
            let (ca_r, cb_r) = (&*cols_p.add(a), &*cols_p.add(b));
            let (Some(ha_arr), Some(hb_arr)) = (cached_hashes.get(a), cached_hashes.get(b)) else {
                continue;
            };
            for r in 0..nr {
                if col_is_null(ca_r, r) || col_is_null(cb_r, r) {
                    continue;
                }
                let (ha_v, hb_v) = (
                    ha_arr.get(r).copied().unwrap_or(0),
                    hb_arr.get(r).copied().unwrap_or(0),
                );
                let (ha, hb) = if swapped { (hb_v, ha_v) } else { (ha_v, hb_v) };
                builder.add_joint_slot_hash(slot, ha, hb);
            }
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_col_stats_codes(
    b: *mut c_void,
    c: c_int,
    dict: *const CDictEnc,
    seen: *const u64,
) {
    unsafe {
        let ndv = sift_f2d_col_stats_ndv(b, c);
        let dr = &*dict;
        for i in 0..(dr.n as usize) {
            if ((*seen.add(i >> 6)) & (1u64 << (i & 63))) != 0 {
                sift_f2d_ndv_add_bytes(ndv, (*dr.p.add(i)).cast::<u8>(), *dr.len.add(i));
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
            for (c, &d) in sift_pg_base::guard::opt_slice(dicts, nc.max(0) as usize)
                .iter()
                .enumerate()
            {
                if d.is_null() {
                    continue;
                }
                let dr = &*d;
                let ndv = sift_f2d_col_stats_ndv(b.cast(), c as c_int);
                for i in 0..(dr.n as usize) {
                    sift_f2d_ndv_add_bytes(ndv, (*dr.p.add(i)).cast::<u8>(), *dr.len.add(i));
                }
                sift_f2d_col_stats_set_ndv_exact(b.cast(), c as c_int, dr.n);
            }
        }
        crate::f2::storage::meta::stats::sift_col_stats_finish(b.cast(), ng, len)
    }
}
pub unsafe fn sift_rs_part_col_stats(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    cs: *mut c_void,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        if sift_f2d_part_section(part, SEC_COL_STATS).is_null() {
            return Ok(());
        }
        let mut blob = ptr::null_mut();
        let len = sift_pg_base::guard::host_out(0u64, |output, eb| {
            sift_f2d_part_read_sec_try(rel, part, SEC_COL_STATS, output, &mut blob, eb)
        })?;
        let hdr = &*part.cast::<CPartHeaderData>();
        let emsg = crate::f2::storage::meta::stats::sift_col_stats_open(
            blob,
            len,
            hdr.ncols,
            hdr.ngranules,
            cs.cast(),
        );
        if !emsg.is_null() {
            let s = core::ffi::CStr::from_ptr(emsg)
                .to_str()
                .unwrap_or("corrupt col stats");
            return Err(corrupt_err(format!("{s}.")));
        }
        *ok_out = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2_marks_join(
    rel: *mut sift_abi::HostRel,
    src: *const *mut sift_pg_col::host::types::CSiftPart,
    n: c_int,
    secs: *mut CCrcSecInput,
    nsec: &mut c_int,
    ext_flags: *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nu = n.max(0) as usize;
        let read_all_blobs =
            |tag: u16| -> Result<(Vec<*const c_void>, Vec<u64>, usize), sift_host::SiftError> {
                let mut blobs: Vec<*const c_void> = vec![ptr::null(); nu];
                let mut lens: Vec<u64> = vec![0; nu];
                let mut have = 0usize;
                for i in 0..nu {
                    let mut b = ptr::null_mut();
                    let mut l = 0u64;
                    if let Err(e) = sift_pg_base::host_result!(sift_f2d_part_read_sec_try(
                        rel,
                        *src.add(i),
                        tag,
                        &mut l,
                        &mut b
                    )) {
                        for pb in &blobs[..i] {
                            if !pb.is_null() {
                                pg_free(pb.cast_mut());
                            }
                        }
                        return Err(e);
                    }
                    blobs[i] = b;
                    lens[i] = l;
                    if !b.is_null() {
                        have += 1;
                    }
                }
                Ok((blobs, lens, have))
            };
        let (mblobs, mlens, mhave) = read_all_blobs(SEC_MERGEABLE_STATS)?;
        if mhave == nu && nu > 0 {
            let mut mlen = 0u64;
            let mjoined = sift_mstats_merge(mblobs.as_ptr(), mlens.as_ptr(), n, &mut mlen);
            if !mjoined.is_null() {
                sift_f2d_part_add_section(
                    secs,
                    nsec,
                    SEC_MERGEABLE_STATS,
                    0,
                    mjoined.cast(),
                    mlen,
                    false,
                );
            }
        }
        let specs = [
            (SEC_KEY_MARKS, SIFT_PART_EXT_KEY_MARKS),
            (SEC_COL_STATS, SIFT_PART_EXT_COL_STATS),
            (SEC_TIME_DAYMASK, 0u8),
        ];
        for (tag, flag) in specs {
            let (blobs, lens, have) = match read_all_blobs(tag) {
                Ok(v) => v,
                Err(e) => {
                    for mb in &mblobs {
                        if !mb.is_null() {
                            pg_free(mb.cast_mut());
                        }
                    }
                    return Err(e);
                }
            };
            if have == nu && nu > 0 {
                let mut len = 0u64;
                let (mbp, mlp) = if mhave == nu {
                    (mblobs.as_ptr(), mlens.as_ptr())
                } else {
                    (ptr::null(), ptr::null())
                };
                let joined = match tag {
                    SEC_KEY_MARKS => {
                        sift_key_marks_concat(blobs.as_ptr(), lens.as_ptr(), n, &mut len)
                    }
                    SEC_COL_STATS => sift_col_stats_merge_with_mstats(
                        blobs.as_ptr(),
                        lens.as_ptr(),
                        mbp,
                        mlp,
                        n,
                        &mut len,
                    ),
                    SEC_TIME_DAYMASK => {
                        sift_daymask_concat(blobs.as_ptr(), lens.as_ptr(), n, &mut len)
                    }
                    _ => ptr::null_mut(),
                };
                if !joined.is_null() {
                    sift_f2d_part_add_section(secs, nsec, tag, 0, joined.cast(), len, false);
                    *ext_flags |= flag;
                }
            }
            for pb in blobs {
                if !pb.is_null() {
                    pg_free(pb.cast_mut());
                }
            }
        }
        for mb in mblobs {
            if !mb.is_null() {
                pg_free(mb.cast_mut());
            }
        }
        let _ = pg_alloc;
        Ok(())
    }
}
pub unsafe fn sift_f2_seed_filter(
    p_0: *mut sift_abi::HostRel,
    p_1: *const sift_pg_col::host::types::CSiftPart,
    p_2: *const c_void,
    p_3: *const CColPred,
    p_4: c_int,
    p_5: *mut c_void,
) {
    unsafe { pg_result(p_0, || sift_rs_f2_seed_filter(p_0, p_1, p_2, p_3, p_4, p_5)) };
}
pub unsafe fn sift_rs_f2_seed_filter(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    d: *const c_void,
    preds: *const CColPred,
    npreds: c_int,
    af: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let _eb = SiftErrBuf::default();
    unsafe { sift_f2d_seed_filter_apply_try(rel, part, d.cast(), preds, npreds, af.cast()) }?;
    Ok(())
}
