mod codec_build;
pub(crate) use self::codec_build::sift_r3_p1_build_shared_codecs;

pub(crate) enum WorkerSummary<'a> {
    Local(&'a CP1WorkerSummary),
    Serialized(&'a [u8]),
}
use crate::c::limit_of;
use crate::f2::storage::abi::base::{CColIn, CColPromo};
use crate::f2::storage::abi::granule::{CStringInfoData, SIFT_FSST_SIZE, SIFT_PROMO_NONE};
use crate::f2::storage::abi::granule_gp::{
    CR3DictEnc, SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_CHINT_AUTO,
    SIFT_CHINT_UUID, SIFT_TIER_COLD_L2, host_colz_compress, sift_fsst_encode, sift_r3_fsst_put_table_try,
    sift_r3_mcxt_current, tier_is_cold, train_fsst,
};
use crate::f2::storage::codec::p1::summary::{dict_set_insert_id, p1_dict_set_free_impl, rd_bytes, rd_u32, rd_u64};
use crate::f2::storage::codec::p1::wire::{build_dictsec, shared_dict_code_impl};
use crate::f2::storage::codec::p1::{
    CBuildSharedCodecs, CDictLookup, CF2Rel, CP1ColSummary, CP1ScopeCol, CP1WorkerSummary, CPartCodecs, P1_HLL_REGS,
    P1_SUM_MAGIC, SIFT_P1_F8_SAMPLES, SIFT_P1_GLOBAL_BYTES_CAP, SIFT_P1_GLOBAL_DICT_CAP, SIFT_P1_INT_CARD_CAP,
    SIFT_P1_STR_SAMPLE_BYTES, SIFT_P1_STR_SAMPLES, SIFT_PAG_DIST_BM_BITS, SIFT_ZSTD_DICT_MIN_BYTES, SIFT_ZSTD_L2_LEVEL,
    sift_r3_p1_cdict_disown, sift_r3_p1_cdict_in, sift_r3_p1_mem_delete_release, sift_r3_p1_zstd_compress_zdict,
    sift_r3_p1_zstd_train_dict,
};
use crate::f2::storage::common::{invalid_err, scope_alloc, scope_free};
use crate::f2::storage::granule::enc::{sb_free, sb_init};
use crate::f2::storage::granule::enc_str::sift_part_dict_max;
use crate::f2::storage::l0::rowbuf::SIFT_CHINT_ASTEXT;
use crate::f2::storage::l0::rows::lend;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_f2_l0::rows::{Rows, Values};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::hash::hash_bytes;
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
fn merge_int_stats(m: &mut MergeColState, has_range: bool, imin: i64, imax: i64, ovf: bool, seen: &[i64], ndist: u8) {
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
    const { assert!(64 * 8 == P1_HLL_REGS) };
    for (dw, &sw) in dst.iter_mut().zip(src) {
        let mut db = dw.to_ne_bytes();
        for (d, s) in db.iter_mut().zip(sw.to_ne_bytes()) {
            *d = (*d).max(s);
        }
        *dw = u64::from_ne_bytes(db);
    }
}
use sift_pg_base::pg::{McxtOps, PgBox, context};
fn copy_sample_str<'a>(cx: &'a sift_abi::HostMemCtx, src: &[u8]) -> Result<&'a [u8], SiftError> {
    if src.is_empty() {
        return Ok(c"".to_bytes_with_nul());
    }
    Ok(unsafe { context(cx.as_ptr()) }.alloc_slice(src)?)
}
fn merge_from_local(
    cx: &sift_abi::HostMemCtx,
    mc: &mut [MergeColState],
    sum: &CP1WorkerSummary,
    str_cap: usize,
    f8_cap: usize,
) -> Result<(), SiftError> {
    unsafe {
        let cols = opt_slice(sum.cols, sum.ncols.max(0) as usize);
        for (m, cs) in mc.iter_mut().zip(cols) {
            m.non_null_count += cs.non_null_count;
            m.total_str_bytes += cs.total_str_bytes;
            m.has_exc |= cs.has_exc;
            m.any_key_present |= cs.any_key_present;
            m.any_key_absent |= cs.any_key_absent;
            merge_int_stats(m, cs.has_int_range, cs.int_min, cs.int_max, cs.int_overflow, &cs.int_seen, cs.int_ndist);
            merge_hll(&mut m.hll, &cs.distinct_est_hll);
            if cs.dict_overflow {
                m.dict_overflow = true;
                m.dict_acc.dict_overflow = true;
                p1_dict_set_free_impl(&mut m.dict_acc);
            } else if !m.dict_overflow && cs.dict_n > 0 {
                let dn = cs.dict_n as usize;
                let d_offs = opt_slice(cs.dict_off, dn);
                let d_lens = opt_slice(cs.dict_len, dn);
                let d_freqs = opt_slice(cs.dict_freq, dn);
                let d_buf = opt_slice(cs.dict_bytes.data.cast::<u8>(), cs.dict_bytes.len.max(0) as usize);
                for i in 0..dn {
                    if m.dict_acc.dict_overflow {
                        break;
                    }
                    let off = d_offs[i] as usize;
                    let len = d_lens[i] as usize;
                    let word = &d_buf[off..off + len];
                    let h = hash_bytes(word);
                    let _ = dict_set_insert_id(&mut m.dict_acc, word, h, d_freqs[i], None)?;
                }
                m.dict_overflow = m.dict_acc.dict_overflow;
            }
            if cs.kind == (SIFT_CELL_STR as u8) {
                let ns = cs.nsamples as usize;
                let samps = opt_slice(cs.str_samp, ns);
                let tags = opt_slice(cs.str_samp_tag, ns);
                for (i, &len) in opt_slice(cs.str_samp_len, ns).iter().enumerate() {
                    if m.str_p.len() >= str_cap || m.str_bytes + (len as u64) > SIFT_P1_STR_SAMPLE_BYTES as u64 {
                        break;
                    }
                    let word = opt_slice(samps[i].cast::<u8>(), len as usize);
                    let sp = copy_sample_str(cx, word)?.as_ptr().cast();
                    m.str_p.push(sp);
                    m.str_len.push(len);
                    m.str_tag.push(tags[i]);
                    m.str_bytes += len as u64;
                }
            } else if cs.kind == (SIFT_CELL_F8 as u8) {
                let f8s = opt_slice(cs.f8_samp, cs.nsamples as usize);
                let take = f8_cap.saturating_sub(m.f8.len()).min(f8s.len());
                m.f8.extend_from_slice(&f8s[..take]);
            }
        }
        Ok(())
    }
}
fn merge_from_blob(
    cx: &sift_abi::HostMemCtx,
    mc: &mut [MergeColState],
    ncols: usize,
    blob: &[u8],
    total_rows: &mut u64,
    str_cap: usize,
    f8_cap: usize,
) -> Result<(), SiftError> {
    let mut cur = blob;
    let magic = rd_u32(&mut cur)?;
    let nc = rd_u32(&mut cur)? as usize;
    if magic != P1_SUM_MAGIC || nc != ncols {
        return Err(invalid_err("sift: corrupt p1 summary blob"));
    }
    *total_rows += rd_u64(&mut cur)?;
    for m in mc.iter_mut().take(ncols) {
        let mut fl = [0u8; 8];
        rd_bytes(&mut cur, &mut fl)?;
        let (kind, ovf, has_exc, any_kp, any_ka, has_ir, int_ovf, int_nd) =
            (fl[0], fl[1] != 0, fl[2] != 0, fl[3] != 0, fl[4] != 0, fl[5] != 0, fl[6] != 0, fl[7]);
        if (int_nd as usize) > SIFT_P1_INT_CARD_CAP {
            return Err(invalid_err("sift: corrupt p1 int_ndist"));
        }
        let imin = rd_u64(&mut cur)? as i64;
        let imax = rd_u64(&mut cur)? as i64;
        let mut iseen = [0i64; SIFT_P1_INT_CARD_CAP];
        for slot in iseen.iter_mut().take(int_nd as usize) {
            *slot = rd_u64(&mut cur)? as i64;
        }
        let nn = rd_u64(&mut cur)?;
        let sb = rd_u64(&mut cur)?;
        let mut hll = [0u64; 64];
        for slot in &mut hll {
            *slot = rd_u64(&mut cur)?;
        }
        m.non_null_count += nn;
        m.total_str_bytes += sb;
        m.has_exc |= has_exc;
        m.any_key_present |= any_kp;
        m.any_key_absent |= any_ka;
        merge_int_stats(m, has_ir, imin, imax, int_ovf, &iseen, int_nd);
        merge_hll(&mut m.hll, &hll);
        let dn = rd_u32(&mut cur)? as usize;
        let dbytes = rd_u32(&mut cur)? as usize;
        if ovf {
            m.dict_overflow = true;
            m.dict_acc.dict_overflow = true;
            p1_dict_set_free_impl(&mut m.dict_acc);
        }
        if dn > 0 {
            let need = dn * 4 + dn * 4 + dn * 8 + dbytes;
            if cur.len() < need {
                return Err(invalid_err("sift: p1 dict truncated"));
            }
            let (block, rest) = cur.split_at(need);
            cur = rest;
            let (mut doff_b, rem) = block.split_at(dn * 4);
            let (mut dlen_b, rem) = rem.split_at(dn * 4);
            let (mut dfreq_b, ddata) = rem.split_at(dn * 8);
            for _ in 0..dn {
                if m.dict_acc.dict_overflow {
                    break;
                }
                let oi = rd_u32(&mut doff_b)? as usize;
                let li = rd_u32(&mut dlen_b)? as usize;
                let fi = rd_u64(&mut dfreq_b)?;
                let Some(word) = ddata.get(oi..oi.saturating_add(li)) else {
                    return Err(invalid_err("sift: p1 dict entry out of bounds"));
                };
                let h = hash_bytes(word);
                let _ = dict_set_insert_id(&mut m.dict_acc, word, h, fi, None)?;
            }
            m.dict_overflow = m.dict_acc.dict_overflow;
        }
        let ns = rd_u32(&mut cur)? as usize;
        if kind == (SIFT_CELL_STR as u8) {
            for _ in 0..ns {
                let slen = rd_u32(&mut cur)?;
                let mut stag = [0u8; 1];
                rd_bytes(&mut cur, &mut stag)?;
                if cur.len() < slen as usize {
                    return Err(invalid_err("sift: p1 sample truncated"));
                }
                let (word, rest) = cur.split_at(slen as usize);
                cur = rest;
                if m.str_p.len() < str_cap && m.str_bytes + (slen as u64) <= SIFT_P1_STR_SAMPLE_BYTES as u64 {
                    let sp = copy_sample_str(cx, word)?.as_ptr().cast();
                    m.str_p.push(sp);
                    m.str_len.push(slen);
                    m.str_tag.push(stag[0]);
                    m.str_bytes += slen as u64;
                }
            }
        } else if kind == (SIFT_CELL_F8 as u8) && ns > 0 {
            if cur.len() < ns * 8 {
                return Err(invalid_err("sift: p1 sample truncated"));
            }
            let (mut block, rest) = cur.split_at(ns * 8);
            cur = rest;
            let take = ns.min(f8_cap.saturating_sub(m.f8.len()));
            for _ in 0..take {
                m.f8.push(f64::from_bits(rd_u64(&mut block)?));
            }
        }
    }
    Ok(())
}
pub(crate) fn build_dict_lookup(d: &CR3DictEnc, lk: &mut CDictLookup) -> Result<(), SiftError> {
    unsafe {
        let cap = (d.n * 2).max(16).next_power_of_two() as usize;
        let mask = (cap - 1) as u32;
        let slots = scope_alloc(cap * 4, false)?.leak().as_mut_ptr().cast::<i32>();
        let slots_sl = sift_pg_base::guard::opt_slice_mut(slots, cap);
        slots_sl.fill(-1);
        for (i, (&sp, &sl)) in opt_slice(d.p, d.n as usize).iter().zip(opt_slice(d.len, d.n as usize)).enumerate() {
            let mut at = hash_bytes(opt_slice(sp.cast::<u8>(), sl as usize)) & mask;
            while slots_sl[at as usize] >= 0 {
                at = (at + 1) & mask;
            }
            slots_sl[at as usize] = i as i32;
        }
        lk.slots = slots;
        lk.mask = mask;
        Ok(())
    }
}
fn build_shared_dict<'a>(
    cx: &'a sift_abi::HostMemCtx,
    m: &MergeColState,
    scol: &mut CP1ScopeCol,
) -> Result<Option<PgBox<'a, CR3DictEnc>>, SiftError> {
    unsafe {
        let acc = &m.dict_acc;
        if m.dict_overflow
            || acc.dict_n == 0
            || (acc.dict_n as usize) > SIFT_P1_GLOBAL_DICT_CAP
            || (acc.dict_bytes.len as usize) > SIFT_P1_GLOBAL_BYTES_CAP
        {
            return Ok(None);
        }
        let dn = acc.dict_n as usize;
        let (d_lens, d_offs, d_freqs) =
            (opt_slice(acc.dict_len, dn), opt_slice(acc.dict_off, dn), opt_slice(acc.dict_freq, dn));
        let d_buf = opt_slice(acc.dict_bytes.data.cast::<u8>(), acc.dict_bytes.len.max(0) as usize);
        let mut order: Vec<usize> = (0..dn).collect();
        let entry_bytes = |idx: usize| -> &[u8] {
            let (off, l) = (d_offs[idx] as usize, d_lens[idx] as usize);
            if l == 0 { &[] } else { &d_buf[off..off + l] }
        };
        sift_host::sort::sort_by(&mut order[..], &mut |&a, &b| entry_bytes(a).cmp(entry_bytes(b)));
        let maxnd = sift_part_dict_max(m.non_null_count);
        let use_part_dict = maxnd > 0 && acc.dict_n <= maxnd;
        let d = context(cx.as_ptr()).boxed(CR3DictEnc {
            n: acc.dict_n,
            _pad0: 0,
            p: scope_alloc(dn * core::mem::size_of::<*const c_char>(), false)?.leak().as_mut_ptr().cast(),
            len: scope_alloc(dn * 4, false)?.leak().as_mut_ptr().cast(),
            row_codes: core::ptr::null_mut(),
            nrows: 0,
            _pad1: 0,
        })?;
        scol.dict_n = d.n;
        scol.dict_str = d.p;
        scol.dict_len = d.len;
        scol.dict_freq = scope_alloc(dn * 8, false)?.leak().as_mut_ptr().cast();
        let (out_len, out_p, out_freq) = (
            sift_pg_base::guard::opt_slice_mut(d.len, dn),
            sift_pg_base::guard::opt_slice_mut(d.p, dn),
            sift_pg_base::guard::opt_slice_mut(scol.dict_freq, dn),
        );
        for (i, &id) in order.iter().enumerate() {
            out_len[i] = d_lens[id];
            out_p[i] = copy_sample_str(cx, entry_bytes(id))?.as_ptr().cast();
            out_freq[i] = d_freqs[id];
        }
        Ok(use_part_dict.then_some(d))
    }
}
