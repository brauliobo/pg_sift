use crate::c::CAbiHost;
use crate::core::ctest::{
    COL_TEST_IS_NULL, COL_TEST_LUT, COL_TEST_NON_NULL, COL_TEST_NONE, COL_TEST_NOT_NULL, COL_TEST_NOT_RANGE,
    COL_TEST_NOT_SET, COL_TEST_RANGE, COL_TEST_SET, COL_TEST_STRS, SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_EQ,
    SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_ICONTAINS, SIFT_COL_CMP_IN, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT,
    SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTCONTAINS, SIFT_COL_CMP_NOTIN, SIFT_COL_CMP_SUFFIX, SiftCStrSetC, SiftCTestC,
    SiftColPredC, cstrset_has, key_matches,
};
use crate::core::{SIFT_COLENC_CC, SIFT_COLENC_CONST, bit_test, str_prefix, words_of};
use crate::table::col::dict_order::{sift_cstr_matches, sift_cstrs_contains};
use core::ffi::{c_char, c_int};
use sift_abi::bits::mask_words;
use sift_codec::CcChunk;
use sift_f1_store::chunk::{Bitmap, Chunk};
use sift_host::SiftError;
const STRS_PREFIX_MAXIN: c_int = 16;
const SET_RANGES_MAX: u32 = 8;
const SPARSE_RATIO: u64 = 16;
fn bits_fill(bits: &mut [u64], n: u32) {
    let cw = words_of(n);
    for (w, slot) in bits[..cw].iter_mut().enumerate() {
        *slot = if w == (n / 64) as usize { (1u64 << (n % 64)) - 1 } else { u64::MAX };
    }
}
fn codec_maxval(c: &Chunk<'_>) -> u64 {
    if c.enc == SIFT_COLENC_CONST {
        0
    } else if c.bits >= 64 {
        u64::MAX
    } else {
        (1u64 << c.bits) - 1
    }
}
fn chunk_range_inner(c: &Chunk<'_>, lo: i64, hi: i64, tmp: &mut [u64]) -> Result<(), SiftError> {
    tmp.fill(0);
    if c.enc == SIFT_COLENC_CC {
        return CcChunk::open_rows(c.payload, false, c.n, &CAbiHost)?.filter(lo, hi, tmp);
    }
    if lo > hi || hi < c.base {
        return Ok(());
    }
    let ulo = if lo <= c.base { 0u64 } else { (lo as u64).wrapping_sub(c.base as u64) };
    let uhi = ((hi as u64).wrapping_sub(c.base as u64)).min(codec_maxval(c));
    if ulo > uhi {
        return Ok(());
    }
    if c.enc == SIFT_COLENC_CONST {
        bits_fill(tmp, c.n);
        return Ok(());
    }
    for (i, &k) in c.keys(&CAbiHost)?.iter().enumerate() {
        if k >= lo && k <= hi {
            tmp[i >> 6] |= 1u64 << (i & 63);
        }
    }
    Ok(())
}
fn chunk_lut_inner(t: &SiftCTestC, c: &Chunk<'_>, tmp: &mut [u64]) -> Result<(), SiftError> {
    unsafe {
        tmp.fill(0);
        if c.enc == SIFT_COLENC_CONST {
            if c.base >= 0
                && (c.base as u64) < u64::from(t.lutbits)
                && bit_test(
                    crate::guard::opt_slice(t.lut, sift_abi::bits::mask_words(t.lutbits as usize)),
                    c.base as u32,
                )
            {
                bits_fill(tmp, c.n);
            }
            return Ok(());
        }
        let limit = u64::from(t.lutbits);
        for (i, &k) in c.keys(&CAbiHost)?.iter().enumerate() {
            if c.nulls.get(i as u32) {
                continue;
            }
            if k < 0 || (k as u64) >= limit {
                return Err(SiftError::corrupt_data(format!(
                    "invalid column chunk: a code is past the table it indexes ({limit} entries)"
                )));
            }
            if bit_test(crate::guard::opt_slice(t.lut, sift_abi::bits::mask_words(t.lutbits as usize)), k as u32) {
                tmp[i >> 6] |= 1u64 << (i & 63);
            }
        }
        Ok(())
    }
}
fn strs_match_inner(op: c_int, p: &SiftColPredC, set: Option<&SiftCStrSetC>, s: &[u8]) -> bool {
    unsafe {
        match op as u32 {
            SIFT_COL_CMP_EQ => {
                let c0 = &*p.vals;
                let cs = c0.str_bytes();
                s == cs
            }
            SIFT_COL_CMP_IN => cstrset_has(set, s),
            _ => sift_cstr_matches(op, s.as_ptr().cast::<c_char>(), s.len() as u32, p.vals),
        }
    }
}
fn istr_candidates(c: &Chunk<'_>, op: c_int, p: &SiftColPredC) -> Result<Option<Vec<u64>>, SiftError> {
    if ((op as u32) == SIFT_COL_CMP_IN && p.nvals > STRS_PREFIX_MAXIN)
        || (op as u32) == SIFT_COL_CMP_CONTAINS
        || (op as u32) == SIFT_COL_CMP_ICONTAINS
        || (op as u32) == SIFT_COL_CMP_SUFFIX
    {
        return Ok(None);
    }
    let Some(cc) = c.text_prefixes(&CAbiHost)? else {
        return Ok(None);
    };
    let nw = mask_words(c.n as usize);
    let mut cand = vec![0u64; nw];
    unsafe {
        let vals = sift_pg_base::guard::opt_slice(p.vals, p.nvals.max(0) as usize);
        let k0 = vals.first().map_or(0, |c0| str_prefix(c0.str_bytes()));
        match op as u32 {
            SIFT_COL_CMP_EQ => cc.filter(k0, k0, &mut cand)?,
            SIFT_COL_CMP_IN => {
                let mut one = vec![0u64; nw];
                for ci in vals {
                    let ki = str_prefix(ci.str_bytes());
                    one.fill(0);
                    cc.filter(ki, ki, &mut one)?;
                    for w in 0..nw {
                        cand[w] |= one[w];
                    }
                }
            }
            SIFT_COL_CMP_LT | SIFT_COL_CMP_LE => cc.filter(i64::MIN, k0, &mut cand)?,
            SIFT_COL_CMP_GT | SIFT_COL_CMP_GE => cc.filter(k0, i64::MAX, &mut cand)?,
            _ => {
                let c0 = &*p.vals;
                let mut pad = [0xFFu8; 8];
                let copy = (c0.len as usize).min(8);
                if copy > 0 {
                    pad[..copy].copy_from_slice(&c0.str_bytes()[..copy]);
                }
                let hi = if c0.len >= 8 { k0 } else { str_prefix(&pad) };
                cc.filter(k0, hi, &mut cand)?;
            }
        }
    }
    Ok(Some(cand))
}
fn chunk_strs_inner(t: &SiftCTestC, c: &Chunk<'_>, tmp: &mut [u64]) -> Result<(), SiftError> {
    unsafe {
        tmp.fill(0);
        let p = &*t.pred;
        let op = (match p.op as u32 {
            SIFT_COL_CMP_NE => SIFT_COL_CMP_EQ,
            SIFT_COL_CMP_NOTIN => SIFT_COL_CMP_IN,
            SIFT_COL_CMP_NOTCONTAINS => SIFT_COL_CMP_CONTAINS,
            other => other,
        }) as i32;
        let cand = istr_candidates(c, op, p)?;
        let cw = words_of(c.n);
        if let Some(ref cv) = cand
            && !cv[..cw].iter().any(|&w| w != 0)
        {
            return Ok(());
        }
        let (off, bytes) = c.texts(&CAbiHost)?;
        if (op as u32) == SIFT_COL_CMP_CONTAINS || (op as u32) == SIFT_COL_CMP_ICONTAINS {
            sift_cstrs_contains(
                tmp.as_mut_ptr(),
                bytes.as_ptr().cast::<c_char>(),
                off.as_ptr(),
                c.n,
                op,
                p.vals,
                p.nvals,
            );
        } else {
            for w in 0..cw {
                let mut m = match cand {
                    Some(ref cv) => cv[w],
                    None => u64::MAX,
                };
                if w == (c.n / 64) as usize {
                    m &= (1u64 << (c.n % 64)) - 1;
                }
                while m != 0 {
                    let tz = m.trailing_zeros() as usize;
                    let i = w * 64 + tz;
                    if !c.nulls.get(i as u32) {
                        let s0 = off[i] as usize;
                        let s1 = off[i + 1] as usize;
                        if strs_match_inner(op, p, t.strset.as_ref(), &bytes[s0..s1]) {
                            tmp[w] |= 1u64 << tz;
                        }
                    }
                    m &= m - 1;
                }
            }
        }
        Ok(())
    }
}
fn clear_rows(bits: &mut [u64], rows: Bitmap<'_>) {
    bits.iter_mut().zip(rows.words()).for_each(|(bits, rows)| *bits &= !rows);
}
/// Keeps in `bits` the rows of `chunk` that pass the test.
///
/// # Safety
/// The set, the table, the predicate and its constants that `test` points to are alive.
pub(crate) fn ctest_run(test: &SiftCTestC, chunk: &Chunk<'_>, bits: &mut [u64]) -> Result<(), SiftError> {
    let bits = &mut bits[..mask_words(chunk.n as usize)];
    match test.kind {
        COL_TEST_NONE => bits.fill(0),
        COL_TEST_IS_NULL => {
            bits.iter_mut().enumerate().for_each(|(at, bits)| *bits &= chunk.nulls.word(at));
        }
        COL_TEST_NON_NULL | COL_TEST_NOT_NULL => clear_rows(bits, chunk.nulls),
        _ => {
            let left = bits.iter().map(|word| u64::from(word.count_ones())).sum::<u64>();
            if test.kind != COL_TEST_STRS && left * SPARSE_RATIO <= u64::from(chunk.n) {
                run_on_rows(test, chunk, left as usize, bits)?;
            } else {
                // SAFETY: as for this function.
                { run_on_all(test, chunk, bits) }?;
            }
            clear_rows(bits, chunk.nulls);
        }
    }
    Ok(())
}
fn run_on_rows(test: &SiftCTestC, chunk: &Chunk<'_>, left: usize, bits: &mut [u64]) -> Result<(), SiftError> {
    if left == 0 {
        return Ok(());
    }
    let mut rows = Vec::with_capacity(left);
    for (at, &word) in bits.iter().enumerate() {
        let mut word = word;
        while word != 0 {
            rows.push(at as u32 * 64 + word.trailing_zeros());
            word &= word - 1;
        }
    }
    let mut keys = vec![0; left];
    chunk.keys_at(&CAbiHost, &rows, &mut keys)?;
    for (row, _) in rows.iter().zip(keys).filter(|(_, key)| !key_matches(test, *key)) {
        bits[(row / 64) as usize] &= !(1 << (row % 64));
    }
    Ok(())
}
/// # Safety
/// As for `ctest_run`.
fn run_on_all(test: &SiftCTestC, chunk: &Chunk<'_>, bits: &mut [u64]) -> Result<(), SiftError> {
    let mut hits = vec![0; bits.len()];
    let mut negate = matches!(test.kind, COL_TEST_NOT_RANGE | COL_TEST_NOT_SET);
    unsafe {
        match test.kind {
            COL_TEST_RANGE | COL_TEST_NOT_RANGE => chunk_range_inner(chunk, test.lo, test.hi, &mut hits)?,
            COL_TEST_LUT => chunk_lut_inner(test, chunk, &mut hits)?,
            COL_TEST_STRS => {
                // SAFETY: a test of texts has a predicate, alive as the caller guarantees.
                let op = (*test.pred).op as u32;
                negate = matches!(op, SIFT_COL_CMP_NE | SIFT_COL_CMP_NOTIN | SIFT_COL_CMP_NOTCONTAINS);
                chunk_strs_inner(test, chunk, &mut hits)?;
            }
            COL_TEST_SET if !test.chain && test.nset <= SET_RANGES_MAX => {
                // SAFETY: the set has `nset` keys, alive as the caller guarantees.
                let set = crate::guard::opt_slice(test.set, test.nset as usize);
                let mut one = vec![0; bits.len()];
                for run in set.chunk_by(|&a, &b| a != i64::MAX && b == a + 1) {
                    chunk_range_inner(chunk, run[0], run[run.len() - 1], &mut one)?;
                    hits.iter_mut().zip(&one).for_each(|(hits, one)| *hits |= one);
                }
            }
            COL_TEST_SET if test.chain => mark(&chunk.keys(&CAbiHost)?, &mut hits, |key| chain_has(test, key)),
            _ => {
                negate = false;
                mark(&chunk.keys(&CAbiHost)?, &mut hits, |key| key_matches(test, key));
            }
        }
    }
    let flip = if negate { u64::MAX } else { 0 };
    bits.iter_mut().zip(hits).for_each(|(bits, hits)| *bits &= hits ^ flip);
    Ok(())
}
fn mark(keys: &[i64], hits: &mut [u64], passes: impl Fn(i64) -> bool) {
    for (keys, hits) in keys.chunks(64).zip(hits) {
        *hits = keys.iter().rev().fold(0, |word, &key| word << 1 | u64::from(passes(key)));
    }
}
fn chain_has(test: &SiftCTestC, key: i64) -> bool {
    let x = key as u64 ^ test.chain_flip;
    let low = x & x.wrapping_neg();
    (test.chain_bmin..=test.chain_bmax).contains(&low) && x == ((test.chain_c & low.wrapping_neg()) << 1) + low
}
