pub mod eval;
pub use self::eval::{sift_granule_filter_compressed_live_a, sift_r3_granule_filter_compressed_live};
use super::*;
use sift_pg_base::guard::{opt_slice, some_slice};
pub(super) fn predicate_bytes(p: &CColPred, index: usize) -> &[u8] {
    unsafe {
        let Some(vals) = some_slice(p.vals, index + 1) else {
            return &[];
        };
        let value = &vals[index];
        opt_slice(core::ptr::with_exposed_provenance::<u8>(value.v_bits as usize), value.len as usize)
    }
}
fn fsst_needle_make(t: &crate::codec::SiftFsst, needle: &[u8], is_prefix: bool) -> Result<CFsstNeedle, SiftError> {
    let nlen = needle.len() as u32;
    let enc = { scope_alloc(2 * needle.len() + 2, false)?.leak().as_mut_ptr() }.cast::<u8>();
    let mut raw = nlen;
    let elen = unsafe {
        let tptr = core::ptr::from_ref(t).cast();
        let nptr = needle.as_ptr().cast();
        if is_prefix {
            sift_fsst_encode_safe_prefix(tptr, nptr, nlen, enc, &mut raw)
        } else {
            sift_fsst_encode(tptr, nptr, nlen, enc)
        }
    };
    Ok(CFsstNeedle { enc, elen, raw })
}
#[inline]
fn fsst_hash(s: &[u8]) -> u32 {
    let mut h: u32 = 2_166_136_261;
    for &b in s {
        h = (h ^ (b as u32)).wrapping_mul(16_777_619);
    }
    h
}
#[derive(Debug)]
pub struct FsstPredicate {
    cache: CFsstPredCache,
    needles: ScopeSlice<CFsstNeedle>,
    table: Option<ScopeSlice<CFsstHashSlot>>,
}

impl Drop for FsstPredicate {
    fn drop(&mut self) {
        for needle in &self.needles[..self.cache.n as usize] {
            unsafe { scope_free(needle.enc.cast()) };
        }
    }
}

impl FsstPredicate {
    pub fn leak<'a>(self) -> Result<&'a mut CFsstPredCache, SiftError> {
        let mut header = ScopeSlice::zeroed(1)?;
        header[0] = self.cache;
        core::mem::forget(self);
        Ok({ &mut header.leak()[0] })
    }
}

pub fn fsst_pred_prepare_impl(fsst: &crate::codec::SiftFsst, p: &CColPred) -> Result<FsstPredicate, SiftError> {
    unsafe {
        let set = p.op == (SIFT_COL_CMP_IN as i32) || p.op == (SIFT_COL_CMP_NOTIN as i32);
        let n = if set { p.nvals } else { 1 };
        let mut prepared = FsstPredicate {
            cache: CFsstPredCache::new_zeroed(),
            needles: ScopeSlice::zeroed(n.max(1) as usize)?,
            table: None,
        };
        let fc = &mut prepared.cache;
        fc.fsst = core::ptr::from_ref(fsst).cast();
        fc.needles = prepared.needles.as_mut_ptr();
        fc.min_elen = u32::MAX;
        for j in 0..n as usize {
            let needle = predicate_bytes(p, j);
            let nd = fsst_needle_make(fsst, needle, p.op == (SIFT_COL_CMP_PREFIX as i32))?;
            prepared.needles[j] = nd;
            fc.n += 1;
            if nd.elen < fc.min_elen {
                fc.min_elen = nd.elen;
            }
            if nd.elen > fc.max_elen {
                fc.max_elen = nd.elen;
            }
            if nd.elen < 64 {
                fc.len_mask |= 1u64 << nd.elen;
            } else {
                fc.has_long = true;
            }
        }
        if set && n > FSST_SET_MIN {
            let cap = ((n as u32) * 2).max(16).next_power_of_two();
            let table = prepared.table.insert(ScopeSlice::zeroed(cap as usize)?);
            fc.ht = table.as_mut_ptr();
            fc.ht_mask = cap - 1;
            for (j, &nd) in prepared.needles[..n as usize].iter().enumerate() {
                let slice = if nd.elen == 0 { &[] } else { sift_pg_base::guard::opt_slice(nd.enc, nd.elen as usize) };
                let h = fsst_hash(slice);
                let mut at = h & fc.ht_mask;
                while table[at as usize].idx != 0 {
                    at = (at + 1) & fc.ht_mask;
                }
                table[at as usize] = CFsstHashSlot { hash: h, idx: (j as u32) + 1 };
            }
        }
        Ok(prepared)
    }
}
fn fsst_set_contains(fc: &CFsstPredCache, s: &[u8]) -> bool {
    unsafe {
        let h = fsst_hash(s);
        let mut at = h & fc.ht_mask;
        loop {
            let slot = opt_slice(fc.ht, fc.ht_mask as usize + 1)[at as usize];
            if slot.idx == 0 {
                return false;
            }
            if slot.hash == h {
                let nd = opt_slice(fc.needles, fc.n as usize)[slot.idx as usize - 1];
                if nd.elen as usize == s.len() {
                    let ns = if nd.elen == 0 { &[] } else { sift_pg_base::guard::opt_slice(nd.enc, nd.elen as usize) };
                    if ns == s {
                        return true;
                    }
                }
            }
            at = (at + 1) & fc.ht_mask;
        }
    }
}
#[inline]
fn dense_and(probe: &mut [u64], live: Option<&[u64]>) {
    if let Some(live) = live {
        for (dst, &mask) in probe.iter_mut().zip(live) {
            *dst &= mask;
        }
    }
}

fn fsst_rows(
    f: &CFsstChunk,
    nn: usize,
    enc_s: &[u8],
    hi: i64,
    probe: &[u64],
    dense: &mut [u64],
    tail_s: &[u8],
) -> bool {
    let elen = enc_s.len() as u32;
    let tail_len = tail_s.len() as u32;
    unsafe {
        let (clens, offs, coded) = (
            some_slice(f.clen, nn).unwrap_or(&[]),
            some_slice(f.off, nn + 1).unwrap_or(&[]),
            some_slice(f.coded, f.coded_bytes as usize).unwrap_or(&[]),
        );
        let mut any = false;
        for (w, &word) in probe.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                let k = ((w as u32) << 6) + bits.trailing_zeros();
                bits &= bits - 1;
                let ku = k as usize;
                let cl = clens[ku];
                if cl < elen as i64 || cl > hi {
                    continue;
                }
                let s = &coded[offs[ku] as usize..];
                if elen > 0 && &s[..elen as usize] != enc_s {
                    continue;
                }
                if tail_len > 0 {
                    let mut out = [0u8; 8 * 2 * 8 + SIFT_FSST_SLACK as usize + 16];
                    let rem = (cl as u32) - elen;
                    let take = rem.min(2 * tail_len);
                    let tail_p = s[elen as usize..].as_ptr();
                    let mut got = sift_fsst_decode(f.t.cast(), tail_p, take, out.as_mut_ptr());
                    if got == u32::MAX && take < rem {
                        got = sift_fsst_decode(f.t.cast(), tail_p, take + 1, out.as_mut_ptr());
                    }
                    if got == u32::MAX || got < tail_len || &out[..tail_len as usize] != tail_s {
                        continue;
                    }
                }
                dense[(k >> 6) as usize] |= 1u64 << (k & 63);
                any = true;
            }
        }
        any
    }
}
fn fsst_each_dense(
    cp: &CCfiltPred,
    f: &mut CFsstChunk,
    nn: u32,
    dense_live: Option<&[u64]>,
    dense: &mut [u64],
) -> Result<bool, SiftError> {
    unsafe {
        let p = &*cp.pred;
        let fc = cp.fsst_part.as_ref().filter(|cache| cache.fsst == f.t);
        let nvals = if p.op == (SIFT_COL_CMP_IN as i32) || p.op == (SIFT_COL_CMP_NOTIN as i32) { p.nvals } else { 1 };
        let mut any = false;
        let mut probe = [0u64; SIFT_CFILT_DENSE_WORDS];
        let nw = (nn as usize).div_ceil(64);
        let lens_rs =
            (crate::host::bindings().runtime.sift_cc_rs_handle)(f.lens.cast::<sift_abi::handles::SiftCc>().as_ref())
                .ok_or_else(crate::storage::codec::core::RsCcHandle::missing)?;
        for j in 0..nvals as usize {
            let needle = predicate_bytes(p, j);
            let (nd, owned) = if let Some(cache) = fc {
                (some_slice(cache.needles, cache.n as usize).unwrap()[j], false)
            } else {
                (fsst_needle_make(&*f.t.cast(), needle, p.op == (SIFT_COL_CMP_PREFIX as i32))?, true)
            };
            let hi = if p.op == (SIFT_COL_CMP_PREFIX as i32) { i64::MAX } else { nd.elen as i64 };
            let st = sift_rs_cc_filter_live(lens_rs, nd.elen as i64, hi, &mut probe[..lens_rs.filter_words()]);
            if let Err(error) = st {
                if owned {
                    scope_free(nd.enc.cast());
                }
                return Err(error);
            }
            dense_and(&mut probe[..nw], dense_live);
            if dense_result_live(&mut probe, None, nn, nn) != SIFT_CFILT_ALL_FALSE {
                let st2 = sift_rs_fsst_chunk_offsets_for(f, nn, Some(&probe));
                if let Err(error) = st2 {
                    if owned {
                        scope_free(nd.enc.cast());
                    }
                    return Err(error);
                }
                let enc_s = if nd.elen == 0 { &[] } else { opt_slice(nd.enc, nd.elen as usize) };
                let tail_s = &needle[nd.raw as usize..];
                any |= fsst_rows(f, nn as usize, enc_s, hi, &probe[..nw], &mut dense[..nw], tail_s);
            }
            if owned {
                scope_free(nd.enc.cast());
            }
        }
        Ok(any)
    }
}
fn fsst_set_dense(
    cp: &CCfiltPred,
    f: &mut CFsstChunk,
    nn: u32,
    dense_live: Option<&[u64]>,
    dense: &mut [u64],
) -> Result<bool, SiftError> {
    unsafe {
        let own;
        let fc: &CFsstPredCache = if !cp.fsst_part.is_null() && (&*cp.fsst_part).fsst == f.t {
            &*cp.fsst_part
        } else {
            own = fsst_pred_prepare_impl(&*f.t.cast(), &*cp.pred)?;
            &own.cache
        };
        let mut probe = [0u64; SIFT_CFILT_DENSE_WORDS];
        let nw = (nn as usize).div_ceil(64);
        let lens_rs =
            (crate::host::bindings().runtime.sift_cc_rs_handle)(f.lens.cast::<sift_abi::handles::SiftCc>().as_ref())
                .ok_or_else(crate::storage::codec::core::RsCcHandle::missing)?;
        let res: Result<bool, SiftError> = (|| {
            sift_rs_cc_filter_live(
                lens_rs,
                fc.min_elen as i64,
                fc.max_elen as i64,
                &mut probe[..lens_rs.filter_words()],
            )?;
            dense_and(&mut probe[..nw], dense_live);
            let mut any = false;
            if dense_result_live(&mut probe, None, nn, nn) != SIFT_CFILT_ALL_FALSE {
                sift_rs_fsst_chunk_offsets_for(f, nn, Some(&probe))?;
                for (w, &pw) in probe.iter().enumerate().take(nw) {
                    let mut bits = pw;
                    while bits != 0 {
                        let k = ((w as u32) << 6) + bits.trailing_zeros();
                        bits &= bits - 1;
                        let el = (*f.clen.add(k as usize)) as u32;
                        let len_ok = if el < 64 { ((fc.len_mask >> el) & 1) != 0 } else { fc.has_long };
                        if !len_ok {
                            continue;
                        }
                        let s = if el == 0 {
                            &[]
                        } else {
                            sift_pg_base::guard::opt_slice(f.coded.add(*f.off.add(k as usize) as usize), el as usize)
                        };
                        if fsst_set_contains(fc, s) {
                            dense[w] |= 1u64 << (k & 63);
                            any = true;
                        }
                    }
                }
            }
            Ok(any)
        })();
        res
    }
}
fn fsst_dense(cp: &CCfiltPred, c: &CChunk, dense_live: Option<&[u64]>, dense: &mut [u64]) -> Result<c_int, SiftError> {
    unsafe {
        let p = &*cp.pred;
        if !matches!(
            p.op as u32,
            SIFT_COL_CMP_EQ | SIFT_COL_CMP_NE | SIFT_COL_CMP_IN | SIFT_COL_CMP_NOTIN | SIFT_COL_CMP_PREFIX
        ) {
            return Ok(SIFT_CFILT_UNSUPPORTED);
        }
        let nn = c.nnonnull as u32;
        let invert = p.op == (SIFT_COL_CMP_NE as i32) || p.op == (SIFT_COL_CMP_NOTIN as i32);
        let set = (p.op == (SIFT_COL_CMP_IN as i32) || p.op == (SIFT_COL_CMP_NOTIN as i32)) && p.nvals > FSST_SET_MIN;
        let mut f = fsst_chunk_zeroed();
        if !sift_rs_fsst_chunk_open(c, &mut f)? {
            return Err(corrupt_err("sift: the symbol table of a string chunk is damaged"));
        }
        dense[..SIFT_CFILT_DENSE_WORDS].fill(0);
        let any = if set {
            fsst_set_dense(cp, &mut f, nn, dense_live, dense)
        } else {
            fsst_each_dense(cp, &mut f, nn, dense_live, dense)
        };
        sift_fsst_chunk_close(&mut f);
        let any = any?;
        if !any {
            return Ok(if invert && nn > 0 { SIFT_CFILT_ALL_TRUE } else { SIFT_CFILT_ALL_FALSE });
        }
        if invert {
            invert_bits(dense, nn);
        }
        Ok(dense_result_live(dense, None, nn, nn))
    }
}
fn validity_words(c: &CChunk, valid: &mut [u64]) {
    let nrows = c.nrows as u32;
    let nw = (nrows as usize).div_ceil(64);
    valid[..nw].fill(0);
    if let sift_granule::selection::Validity::Bitmap(bm) = crate::storage::granule::dec::validity(c) {
        let nbytes = (nrows as usize).div_ceil(8).min(bm.len());
        for (i, chunk) in bm[..nbytes].chunks(8).enumerate() {
            let mut b = [0u8; 8];
            b[..chunk.len()].copy_from_slice(chunk);
            valid[i] = u64::from_ne_bytes(b);
        }
    }
    if (nrows & 63) != 0 {
        valid[nw - 1] &= (1u64 << (nrows & 63)) - 1;
    }
}
fn dense_live_make(c: &CChunk, live: &[u64], dense_live: &mut [u64]) -> u32 {
    let nrows = c.nrows as u32;
    let nw = (nrows as usize).div_ceil(64);
    dense_live.fill(0);
    if c.validity.is_null() {
        dense_live[..nw].copy_from_slice(&live[..nw]);
        dense_clear_tail(dense_live, nrows);
        return dense_live[..nw].iter().map(|w| w.count_ones()).sum();
    }
    let mut valid = [0u64; SIFT_CFILT_WORDS];
    {
        validity_words(c, &mut valid)
    };
    let (mut n, mut rank) = (0u32, 0u32);
    for (w, &vw) in valid.iter().enumerate().take(nw) {
        let mut bits = live[w] & vw;
        while bits != 0 {
            let b = bits.trailing_zeros();
            let k = rank + (vw & ((1u64 << b) - 1)).count_ones();
            dense_live[(k >> 6) as usize] |= 1u64 << (k & 63);
            n += 1;
            bits &= bits - 1;
        }
        rank += vw.count_ones();
    }
    n
}
