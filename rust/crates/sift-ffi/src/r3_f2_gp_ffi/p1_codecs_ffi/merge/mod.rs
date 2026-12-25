//! Live C-ABI cutover replacing the merge & shared-codec builder of `src/col/f2/build/p1_codecs.c`.

mod codec_build;
pub use self::codec_build::sift_r3_p1_build_shared_codecs;

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{
    sift_host_colz_available, sift_host_colz_bound, sift_host_hash_bytes, sift_host_limit_get,
};
use crate::f2d_storage_ffi::abi::{CColIn, CColPromo};
use crate::f2d_storage_ffi::granule_abi::{CStringInfoData, SIFT_FSST_SIZE, SIFT_PROMO_NONE};
use crate::r3_f2_gp_ffi::granule_abi::{
    CR3DictEnc, SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR,
    SIFT_CHINT_AUTO, SIFT_CHINT_UUID, SIFT_TIER_COLD_L2, host_colz_compress, sift_fsst_encode,
    sift_fsst_train, sift_r3_fsst_put_table_try, sift_r3_mcxt_current, sift_r3_mcxt_switch,
    tier_is_cold,
};
use crate::r3_f2_gp_ffi::granule_enc_ffi::{sb_free, sb_init};
use crate::r3_f2_gp_ffi::granule_enc_str_ffi::sift_part_dict_max;
use crate::r3_f2_gp_ffi::p1_codecs_ffi::summary::{
    dict_set_insert_id, p1_dict_set_free_impl, p1_hll_estimate_impl, rd_bytes, rd_u32, rd_u64,
};
use crate::r3_f2_gp_ffi::p1_codecs_ffi::wire::{build_dictsec, shared_dict_code_impl};
use crate::r3_f2_gp_ffi::p1_codecs_ffi::{
    CBuildSharedCodecs, CDictLookup, CF2Rel, CP1ColSummary, CP1ScopeCol, CP1WorkerSummary,
    CPartCodecs, P1_HLL_REGS, P1_SUM_MAGIC, SIFT_P1_F8_SAMPLES, SIFT_P1_GLOBAL_BYTES_CAP,
    SIFT_P1_GLOBAL_DICT_CAP, SIFT_P1_INT_CARD_CAP, SIFT_P1_STR_SAMPLE_BYTES, SIFT_P1_STR_SAMPLES,
    SIFT_PAG_DIST_BM_BITS, SIFT_ZSTD_DICT_MIN_BYTES, SIFT_ZSTD_L2_LEVEL, rowbuf_values,
    sift_r3_p1_cdict_disown, sift_r3_p1_cdict_in, sift_r3_p1_mem_delete_release,
    sift_r3_p1_mem_trim_if_free, sift_r3_p1_preagg_decl_distinct, sift_r3_p1_preagg_v2_plan_try,
    sift_r3_p1_promo_infer_try, sift_r3_p1_zstd_compress_zdict, sift_r3_p1_zstd_train_dict,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::{CRowBuf, SIFT_CHINT_ASTEXT, sift_rowbuf_rows};
use crate::r3_f2_gp_ffi::{err_from_buf, invalid_err, scope_alloc, scope_free};

struct MergeColState {
    kind: u8,
    hint: u8,
    group1: u8,
    astext: bool,
    dict_overflow: bool,
    has_exc: bool,
    any_key_present: bool,
    any_key_absent: bool,
    has_int_range: bool,
    int_overflow: bool,
    int_ndist: u8,
    int_min: i64,
    int_max: i64,
    int_seen: [i64; SIFT_P1_INT_CARD_CAP],
    non_null_count: u64,
    total_str_bytes: u64,
    hll: [u64; 64],
    dict_acc: CP1ColSummary,
    str_p: Vec<*const c_char>,
    str_len: Vec<u32>,
    str_tag: Vec<u8>,
    str_bytes: u64,
    f8: Vec<f64>,
}

fn merge_int_stats(
    m: &mut MergeColState,
    has_range: bool,
    imin: i64,
    imax: i64,
    ovf: bool,
    seen: &[i64],
    ndist: u8,
) {
    if has_range {
        if !m.has_int_range {
            m.int_min = imin;
            m.int_max = imax;
            m.has_int_range = true;
        } else {
            m.int_min = m.int_min.min(imin);
            m.int_max = m.int_max.max(imax);
        }
    }
    if ovf {
        m.int_overflow = true;
    }
    for &sv in seen.iter().take(ndist as usize) {
        if m.int_overflow {
            break;
        }
        let found = m.int_seen[..m.int_ndist as usize].contains(&sv);
        if !found {
            if (m.int_ndist as usize) >= SIFT_P1_INT_CARD_CAP {
                m.int_overflow = true;
            } else {
                m.int_seen[m.int_ndist as usize] = sv;
                m.int_ndist += 1;
            }
        }
    }
}

fn merge_hll(dst: &mut [u64; 64], src: &[u64; 64]) {
    let d = dst.as_mut_ptr().cast::<u8>();
    let s = src.as_ptr().cast::<u8>();
    for i in 0..P1_HLL_REGS {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            if *s.add(i) > *d.add(i) {
                *d.add(i) = *s.add(i);
            }
        }
    }
}

fn copy_sample_str(src: *const c_char, len: u32) -> Result<*const c_char, SiftError> {
    if len == 0 {
        return Ok(c"".as_ptr());
    }
    let dst = scope_alloc(len as usize, false)?.cast::<u8>();
    // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
    unsafe { ptr::copy_nonoverlapping(src.cast::<u8>(), dst, len as usize) };
    Ok(dst.cast::<c_char>().cast_const())
}

fn merge_from_local(
    mc: &mut [MergeColState],
    sum: &CP1WorkerSummary,
    str_cap: usize,
    f8_cap: usize,
) -> Result<(), SiftError> {
    for (c, m) in mc.iter_mut().enumerate().take(sum.ncols as usize) {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let cs = unsafe { &*sum.cols.add(c) };
        m.non_null_count += cs.non_null_count;
        m.total_str_bytes += cs.total_str_bytes;
        m.has_exc |= cs.has_exc;
        m.any_key_present |= cs.any_key_present;
        m.any_key_absent |= cs.any_key_absent;
        merge_int_stats(
            m,
            cs.has_int_range,
            cs.int_min,
            cs.int_max,
            cs.int_overflow,
            &cs.int_seen,
            cs.int_ndist,
        );
        merge_hll(&mut m.hll, &cs.distinct_est_hll);
        if cs.dict_overflow {
            m.dict_overflow = true;
            m.dict_acc.dict_overflow = true;
            p1_dict_set_free_impl(&mut m.dict_acc);
        } else if !m.dict_overflow && cs.dict_n > 0 {
            for i in 0..cs.dict_n as usize {
                if m.dict_acc.dict_overflow {
                    break;
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let p = unsafe { cs.dict_bytes.data.add(*cs.dict_off.add(i) as usize) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let len = unsafe { *cs.dict_len.add(i) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let freq = unsafe { *cs.dict_freq.add(i) };
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let h = unsafe { sift_host_hash_bytes(p.cast::<u8>(), len as usize) };
                let _ = dict_set_insert_id(&mut m.dict_acc, p, len, h, freq, None)?;
            }
            m.dict_overflow = m.dict_acc.dict_overflow;
        }
        if cs.kind == (SIFT_CELL_STR as u8) {
            for i in 0..cs.nsamples as usize {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let len = unsafe { *cs.str_samp_len.add(i) };
                if m.str_p.len() >= str_cap
                    || m.str_bytes + (len as u64) > SIFT_P1_STR_SAMPLE_BYTES as u64
                {
                    break;
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let sp = copy_sample_str(unsafe { *cs.str_samp.add(i) }, len)?;
                m.str_p.push(sp);
                m.str_len.push(len);
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                m.str_tag.push(unsafe { *cs.str_samp_tag.add(i) });
                m.str_bytes += len as u64;
            }
        } else if cs.kind == (SIFT_CELL_F8 as u8) {
            for i in 0..cs.nsamples as usize {
                if m.f8.len() >= f8_cap {
                    break;
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                m.f8.push(unsafe { *cs.f8_samp.add(i) });
            }
        }
    }
    Ok(())
}

fn merge_from_blob(
    mc: &mut [MergeColState],
    ncols: usize,
    blob: *const c_void,
    len: usize,
    total_rows: &mut u64,
    str_cap: usize,
    f8_cap: usize,
) -> Result<(), SiftError> {
    let mut p = blob.cast::<u8>();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let end = unsafe { p.add(len) };
    let magic = rd_u32(&mut p, end)?;
    let nc = rd_u32(&mut p, end)? as usize;
    if magic != P1_SUM_MAGIC || nc != ncols {
        return Err(invalid_err("sift: corrupt p1 summary blob"));
    }
    *total_rows += rd_u64(&mut p, end)?;
    for m in mc.iter_mut().take(ncols) {
        let mut fl = [0u8; 8];
        rd_bytes(&mut p, end, fl.as_mut_ptr(), 8)?;
        let (kind, ovf, has_exc, any_kp, any_ka, has_ir, int_ovf, int_nd) = (
            fl[0],
            fl[1] != 0,
            fl[2] != 0,
            fl[3] != 0,
            fl[4] != 0,
            fl[5] != 0,
            fl[6] != 0,
            fl[7],
        );
        if (int_nd as usize) > SIFT_P1_INT_CARD_CAP {
            return Err(invalid_err("sift: corrupt p1 int_ndist"));
        }
        let imin = rd_u64(&mut p, end)? as i64;
        let imax = rd_u64(&mut p, end)? as i64;
        let mut iseen = [0i64; SIFT_P1_INT_CARD_CAP];
        if int_nd > 0 {
            rd_bytes(
                &mut p,
                end,
                iseen.as_mut_ptr().cast::<u8>(),
                (int_nd as usize) * 8,
            )?;
        }
        let nn = rd_u64(&mut p, end)?;
        let sb = rd_u64(&mut p, end)?;
        let mut hll = [0u64; 64];
        rd_bytes(&mut p, end, hll.as_mut_ptr().cast::<u8>(), 64 * 8)?;
        m.non_null_count += nn;
        m.total_str_bytes += sb;
        m.has_exc |= has_exc;
        m.any_key_present |= any_kp;
        m.any_key_absent |= any_ka;
        merge_int_stats(m, has_ir, imin, imax, int_ovf, &iseen, int_nd);
        merge_hll(&mut m.hll, &hll);
        let dn = rd_u32(&mut p, end)? as usize;
        let dbytes = rd_u32(&mut p, end)? as usize;
        if ovf {
            m.dict_overflow = true;
            m.dict_acc.dict_overflow = true;
            p1_dict_set_free_impl(&mut m.dict_acc);
        }
        if dn > 0 {
            let need = dn * 4 + dn * 4 + dn * 8 + dbytes;
            if (end as usize).saturating_sub(p as usize) < need {
                return Err(invalid_err("sift: p1 dict truncated"));
            }
            let doff_p = p;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let dlen_p = unsafe { doff_p.add(dn * 4) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let dfreq_p = unsafe { dlen_p.add(dn * 4) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let ddata = unsafe { dfreq_p.add(dn * 8) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            p = unsafe { ddata.add(dbytes) };
            for i in 0..dn {
                if m.dict_acc.dict_overflow {
                    break;
                }
                let mut ob = [0u8; 4];
                let mut lb = [0u8; 4];
                let mut fb = [0u8; 8];
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    ptr::copy_nonoverlapping(doff_p.add(i * 4), ob.as_mut_ptr(), 4);
                    ptr::copy_nonoverlapping(dlen_p.add(i * 4), lb.as_mut_ptr(), 4);
                    ptr::copy_nonoverlapping(dfreq_p.add(i * 8), fb.as_mut_ptr(), 8);
                }
                let oi = u32::from_ne_bytes(ob) as usize;
                let li = u32::from_ne_bytes(lb);
                let fi = u64::from_ne_bytes(fb);
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let sp = unsafe { ddata.add(oi).cast::<c_char>() };
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let h = unsafe { sift_host_hash_bytes(sp.cast::<u8>(), li as usize) };
                let _ = dict_set_insert_id(&mut m.dict_acc, sp, li, h, fi, None)?;
            }
            m.dict_overflow = m.dict_acc.dict_overflow;
        }
        let ns = rd_u32(&mut p, end)? as usize;
        if kind == (SIFT_CELL_STR as u8) {
            for _ in 0..ns {
                let slen = rd_u32(&mut p, end)?;
                let mut stag = 0u8;
                rd_bytes(&mut p, end, &mut stag, 1)?;
                if (end as usize).saturating_sub(p as usize) < slen as usize {
                    return Err(invalid_err("sift: p1 sample truncated"));
                }
                if m.str_p.len() < str_cap
                    && m.str_bytes + (slen as u64) <= SIFT_P1_STR_SAMPLE_BYTES as u64
                {
                    let sp = copy_sample_str(p.cast::<c_char>(), slen)?;
                    m.str_p.push(sp);
                    m.str_len.push(slen);
                    m.str_tag.push(stag);
                    m.str_bytes += slen as u64;
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                p = unsafe { p.add(slen as usize) };
            }
        } else if kind == (SIFT_CELL_F8 as u8) && ns > 0 {
            if (end as usize).saturating_sub(p as usize) < ns * 8 {
                return Err(invalid_err("sift: p1 sample truncated"));
            }
            let take = ns.min(f8_cap.saturating_sub(m.f8.len()));
            for i in 0..take {
                let mut fb = [0u8; 8];
                // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
                unsafe { ptr::copy_nonoverlapping(p.add(i * 8), fb.as_mut_ptr(), 8) };
                m.f8.push(f64::from_ne_bytes(fb));
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            p = unsafe { p.add(ns * 8) };
        }
    }
    Ok(())
}

pub(crate) fn build_dict_lookup(d: &CR3DictEnc, lk: &mut CDictLookup) -> Result<(), SiftError> {
    let cap = (d.n * 2).max(16).next_power_of_two();
    let mask = cap - 1;
    let slots = scope_alloc((cap as usize) * 4, false)?.cast::<i32>();
    // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
    unsafe { ptr::write_bytes(slots.cast::<u8>(), 0xFF, (cap as usize) * 4) };
    for i in 0..d.n as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let sp = unsafe { *d.p.add(i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let sl = unsafe { *d.len.add(i) };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let mut at = unsafe { sift_host_hash_bytes(sp.cast::<u8>(), sl as usize) } & mask;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        while unsafe { *slots.add(at as usize) } >= 0 {
            at = (at + 1) & mask;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *slots.add(at as usize) = i as i32 };
    }
    lk.slots = slots;
    lk.mask = mask;
    Ok(())
}

fn build_shared_dict(
    m: &MergeColState,
    scol: &mut CP1ScopeCol,
) -> Result<*mut CR3DictEnc, SiftError> {
    let acc = &m.dict_acc;
    if m.dict_overflow
        || acc.dict_n == 0
        || (acc.dict_n as usize) > SIFT_P1_GLOBAL_DICT_CAP
        || (acc.dict_bytes.len as usize) > SIFT_P1_GLOBAL_BYTES_CAP
    {
        return Ok(ptr::null_mut());
    }
    let dn = acc.dict_n as usize;
    let mut order: Vec<usize> = (0..dn).collect();
    let entry_bytes = |idx: usize| -> &[u8] {
        // SAFETY: `idx < acc.dict_n`.
        unsafe {
            let l = *acc.dict_len.add(idx) as usize;
            if l == 0 {
                &[]
            } else {
                slice::from_raw_parts(
                    acc.dict_bytes
                        .data
                        .add(*acc.dict_off.add(idx) as usize)
                        .cast::<u8>(),
                    l,
                )
            }
        }
    };
    order.sort_by(|&a, &b| entry_bytes(a).cmp(entry_bytes(b)));
    let maxnd = sift_part_dict_max(m.non_null_count);
    let use_part_dict = maxnd > 0 && acc.dict_n <= maxnd;
    let d_ptr = scope_alloc(core::mem::size_of::<CR3DictEnc>(), true)?.cast::<CR3DictEnc>();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let d = unsafe { &mut *d_ptr };
    d.n = acc.dict_n;
    d.p = scope_alloc(dn * core::mem::size_of::<*const c_char>(), false)?.cast();
    d.len = scope_alloc(dn * 4, false)?.cast();
    scol.dict_n = d.n;
    scol.dict_str = d.p;
    scol.dict_len = d.len;
    scol.dict_freq = scope_alloc(dn * 8, false)?.cast();
    for (i, &id) in order.iter().enumerate() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let len = unsafe { *acc.dict_len.add(id) };
        let sp = copy_sample_str(
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { acc.dict_bytes.data.add(*acc.dict_off.add(id) as usize) },
            len,
        )?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *d.len.add(i) = len;
            *d.p.add(i) = sp;
            *scol.dict_freq.add(i) = *acc.dict_freq.add(id);
        }
    }
    if !use_part_dict {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(d_ptr.cast()) };
        return Ok(ptr::null_mut());
    }
    Ok(d_ptr)
}
