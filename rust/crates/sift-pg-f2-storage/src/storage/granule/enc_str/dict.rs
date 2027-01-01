use super::*;
use crate::f2::storage::common::raw_slice;
use crate::storage::granule::ScopeSlice;
use sift_granule::granule_algo::{
    assign_dict_row_codes, count_nonnull_under_limit, dict_lookup_exact, str_total_bytes,
};
use sift_pg_base::host_result;
use sift_pg_base::pg::borrow::PgRef;
fn str_total(col: &CColIn, n: c_int) -> u64 {
    if col.kind != SIFT_CELL_STR as i32 || col.slen.is_null() || n <= 0 {
        return 0;
    }
    let nu = n as usize;
    let (slens, isnull) =
        unsafe { (raw_slice(col.slen, nu), if col.isnull.is_null() { None } else { Some(raw_slice(col.isnull, nu)) }) };
    str_total_bytes(slens, isnull)
}
pub(crate) fn chunk_str_wide_impl(col: &CColIn, n: c_int) -> bool {
    str_total(col, n) >= SIFT_CHUNK_WIDE_STR_MIN
}
pub(crate) unsafe fn chunk_put_inline_impl(
    s: &mut CStringInfoData,
    sp: Option<&mut CChunkSplices>,
    col: &CColIn,
    n: c_int,
    rf: &mut CChunkRef,
) -> Result<(), SiftError> {
    unsafe { put_inline(s, sp, Strings::borrow(col, n))? };
    rf.enc |= SIFT_CENC_STR_INLINE;
    Ok(())
}
#[inline]
unsafe fn splice_add(s: &CStringInfoData, sp: &mut CChunkSplices, bytes: Option<&[u8]>, pad_len: u32) {
    let (p, len) = bytes.map_or((ptr::null(), pad_len), |b| (b.as_ptr().cast(), b.len() as u32));
    unsafe {
        let idx = sp.n as usize;
        *sp.v.add(idx) = CChunkSplice { at: s.len as u32, len, p };
        sp.n += 1;
        sp.bytes += len as u64;
    }
}
pub(crate) unsafe fn chunk_bytes_impl(
    s: &mut CStringInfoData,
    sp: Option<&mut CChunkSplices>,
    value: &[u8],
) -> Result<(), SiftError> {
    if let Some(sp) = sp {
        unsafe { splice_add(s, sp, Some(value), 0) };
        Ok(())
    } else {
        sb_append(s, value)
    }
}
pub(crate) unsafe fn chunk_pad8_impl(s: &mut CStringInfoData, sp: Option<&mut CChunkSplices>) -> Result<(), SiftError> {
    let Some(sp) = sp else { return sb_pad8(s) };
    let pad = ((s.len as u64).wrapping_add(sp.bytes).wrapping_neg() & 7) as u32;
    if pad > 0 {
        unsafe { splice_add(s, sp, None, pad) };
    }
    Ok(())
}
pub(crate) unsafe fn dict_enc_adopt_impl<'a>(
    col: &'a CColIn,
    n: c_int,
    ad: Option<&'a CGranulePartDict>,
) -> Result<Option<PgRef<'a, CR3DictEnc>>, SiftError> {
    unsafe {
        let Some(ad) = ad else {
            return Ok(None);
        };
        if col.kind != SIFT_CELL_STR as i32 || col.hint != SIFT_CHINT_AUTO || col.s.is_null() || ad.n == 0 {
            return Ok(None);
        }
        let nu = n.max(0) as usize;
        let mut row_codes = ScopeSlice::zeroed(nu.max(1))?;
        let off_s = raw_slice(ad.off, ad.n as usize + 1);
        let ok_all = {
            let bytes_s = raw_slice(ad.bytes.cast::<u8>(), off_s[ad.n as usize] as usize);
            let s_arr = raw_slice(col.s, nu);
            let slen_arr = raw_slice(col.slen, nu);
            let nu_opt = if col.isnull.is_null() { None } else { Some(raw_slice(col.isnull, nu)) };
            let rc_s = &mut row_codes[..nu];
            let mut all_ok = true;
            for i in 0..nu {
                if nu_opt.is_some_and(|nv| nv[i]) {
                    rc_s[i] = 0;
                    continue;
                }
                let needle = opt_slice(s_arr[i].cast::<u8>(), slen_arr[i] as usize);
                if let Some(code) = dict_lookup_exact(bytes_s, off_s, ad.n, needle) {
                    rc_s[i] = code;
                } else {
                    all_ok = false;
                    break;
                }
            }
            all_ok
        };
        if !ok_all {
            return Ok(None);
        }
        let bytes = raw_slice(ad.bytes.cast::<u8>(), off_s[ad.n as usize] as usize);
        keep_encoder(off_s.windows(2).map(|pair| Some(&bytes[pair[0] as usize..pair[1] as usize])), row_codes, n)
    }
}
pub unsafe fn sift_r3_dict_enc_build<'a>(
    col: &'a CColIn,
    n: c_int,
) -> Result<Option<PgRef<'a, CR3DictEnc>>, SiftError> {
    unsafe {
        if col.kind != SIFT_CELL_STR as i32 || col.hint != SIFT_CHINT_AUTO {
            return Ok(None);
        }
        let nu = n.max(0) as usize;
        let (slens, isnull_opt) =
            (raw_slice(col.slen, nu), if col.isnull.is_null() { None } else { Some(raw_slice(col.isnull, nu)) });
        let Some(nn_u) = count_nonnull_under_limit(slens, isnull_opt, SIFT_DICT_ENTRY_MAX) else {
            return Ok(None);
        };
        let nn = nn_u as i32;
        let maxnd = sift_part_dict_max(nn as u64) as i32;
        if maxnd == 0 {
            return Ok(None);
        }
        let target = ((nn as u64).min(2 * SIFT_DICT_PART_MAX as u64) * 2) as usize;
        let cap = target.max(16).next_power_of_two();
        let mut code = vec![0u32; nn as usize];
        let mut first = vec![0i32; maxnd as usize + 1];
        let mut slot = vec![0i32; cap];
        let strings = Strings::borrow(col, n);
        let nd = strings.codes(&mut code, &mut first, &mut slot, maxnd);
        drop(slot);
        if nd <= 0 {
            return Ok(None);
        }
        let ndu = nd as usize;
        let order = strings.order(&first[..ndu]);
        let mut rank = vec![0u32; ndu];
        for (i, &ord) in order.iter().enumerate() {
            rank[ord] = i as u32;
        }
        let mut row_codes = ScopeSlice::zeroed(nu.max(1))?;
        let rc_s = &mut row_codes[..nu];
        assign_dict_row_codes(isnull_opt, &code, &rank, rc_s);
        keep_encoder(order.iter().map(|&ord| strings.get(first[ord] as usize)), row_codes, n)
    }
}
unsafe fn keep_encoder<'a>(
    values: impl ExactSizeIterator<Item = Option<&'a [u8]>>,
    codes: ScopeSlice<u32>,
    nrows: i32,
) -> Result<Option<PgRef<'a, CR3DictEnc>>, SiftError> {
    let mut pointers = ScopeSlice::zeroed(values.len())?;
    let mut lengths = ScopeSlice::zeroed(values.len())?;
    for (i, bytes) in values.enumerate() {
        let bytes = bytes.ok_or_else(|| SiftError::invariant("missing dictionary string"))?;
        pointers[i] = bytes.as_ptr().cast();
        lengths[i] = bytes.len() as u32;
    }
    let mut header = ScopeSlice::<CR3DictEnc>::zeroed(1)?;
    unsafe {
        header[0].n = lengths.len() as u32;
        header[0].nrows = nrows;
        header[0].p = pointers.leak().as_mut_ptr();
        header[0].len = lengths.leak().as_mut_ptr();
        header[0].row_codes = codes.leak().as_mut_ptr();
        Ok(PgRef::from_raw(header.leak().as_mut_ptr()))
    }
}
fn chunk_put_spliced_impl(
    body: &mut CPartBuf,
    col: &CColIn,
    n: c_int,
    rf: &mut CChunkRef,
    opt: &CChunkOpts,
) -> Result<(), SiftError> {
    unsafe {
        let mut s = CStringInfoData { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0, pad: 0 };
        let mut splices = vec![CChunkSplice { at: 0, len: 0, p: ptr::null() }; 2 * n.max(0) as usize + 2];
        let mut sp = CChunkSplices { v: splices.as_mut_ptr(), n: 0, _pad: 0, bytes: 0 };
        let r = (|| {
            sb_init(&mut s)?;
            chunk_put_unwrapped_impl(&mut s, Some(&mut sp), col, n, rf, opt)?;
            if sp.bytes > (u32::MAX as u64) - (s.len as u64) {
                return Err(limit_err(
                    format!("sift: a chunk of {} bytes exceeds 4 GiB", sp.bytes + s.len as u64),
                    "Keep fewer or smaller values per row.",
                ));
            }
            let mut at = 0u32;
            for &entry in splices.iter().take(sp.n as usize) {
                let chunk_len = (entry.at - at) as u64;
                if chunk_len > 0 {
                    sift_pg_col::gran::host::part_buf_append(
                        body,
                        sift_pg_base::guard::opt_slice(s.data.add(at as usize), chunk_len as usize),
                    )?;
                }
                if !entry.p.is_null() {
                    if entry.len > 0 {
                        sift_pg_col::gran::host::part_buf_append(
                            body,
                            sift_pg_base::guard::opt_slice(entry.p, entry.len as usize),
                        )?;
                    }
                } else if entry.len > 0 {
                    host_result!(sift_f2d_gran_part_buf_zero(body, entry.len as u64))?;
                }
                at = entry.at;
            }
            let rem = (s.len as u32 - at) as u64;
            if rem > 0 {
                sift_pg_col::gran::host::part_buf_append(
                    body,
                    sift_pg_base::guard::opt_slice(s.data.add(at as usize), rem as usize),
                )?;
            }
            Ok(())
        })();
        sb_free(&mut s);
        r
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_part_dict_max(nn: u64) -> u32 {
    if nn < 64 { 0 } else { (nn * 35 / 100).min(SIFT_DICT_PART_MAX as u64) as u32 }
}
pub fn sift_dict_find(d: &CR3DictEnc, s: &[u8]) -> u32 {
    unsafe { dict_find_impl(d, s) }
}
pub fn sift_chunk_payload(c: &CColIn, n: c_int) -> u64 {
    let mut total = str_total(c, n);
    for i in 0..n as usize {
        total += xp_len(c, i) as u64;
    }
    total
}

pub(crate) fn sift_r3_chunk_put_spliced(
    body: &mut CPartBuf,
    col: &CColIn,
    n: c_int,
    rf: &mut CChunkRef,
    opt: &CChunkOpts,
) -> Result<(), sift_host::SiftError> {
    chunk_put_spliced_impl(body, col, n, rf, opt)
}
unsafe fn dict_find_impl(d: &CR3DictEnc, needle: &[u8]) -> u32 {
    unsafe {
        sift_host::sort::binary_search_usize(0, d.n as usize, |mid| {
            opt_slice((*d.p.add(mid)).cast::<u8>(), *d.len.add(mid) as usize).cmp(needle)
        })
        .map_or(u32::MAX, |mid| mid as u32)
    }
}
pub(crate) unsafe fn dict_code_impl(d: &CR3DictEnc, value: &[u8]) -> Result<u32, SiftError> {
    let code = unsafe { dict_find_impl(d, value) };
    if code == u32::MAX {
        return Err(invalid_err("a string of a column is in the dictionary of its part"));
    }
    Ok(code)
}
pub(crate) unsafe fn chunk_put_str_impl(
    s: &mut CStringInfoData,
    col: &CColIn,
    n: c_int,
    nn: c_int,
    rf: &mut CChunkRef,
    opt: &CChunkOpts,
) -> Result<(), SiftError> {
    unsafe {
        let cold = tier_is_cold(opt.tier);
        let strings = Strings::borrow(col, n);
        let fixed = matches!(col.hint, SIFT_CHINT_UUID | SIFT_CHINT_NUM128 | SIFT_CHINT_INTERVAL)
            && strings.values().all(|value| value.len() == 16);
        if !fixed && col.hint == SIFT_CHINT_VIEW {
            put_view(s, strings, nn)?;
            rf.enc |= SIFT_CENC_STR_VIEW;
            return Ok(());
        }
        if !opt.dict.is_null() && !fixed {
            let dict = &*opt.dict.cast::<CR3DictEnc>();
            let mut c = Vec::with_capacity(nn as usize);
            if col.dcode.is_null() {
                for value in strings.values() {
                    c.push(i64::from(dict_code_impl(dict, value)?));
                }
            } else {
                let nulls = opt_slice(col.isnull, n as usize);
                for (i, &code) in opt_slice(col.dcode, n as usize).iter().enumerate() {
                    if nulls.is_empty() || !nulls[i] {
                        c.push(i64::from(code));
                    }
                }
            }
            put_cc_ints_impl(s, &c, opt)?;
            rf.enc |= SIFT_CENC_DICT_CODE | SIFT_ENC_PART_DICT;
            return Ok(());
        }
        if nn >= 8 {
            let mut code = vec![0u32; nn as usize];
            let (nd, first) = if cold {
                let maxnd = if fixed { (nn / 4).min(SIFT_DICT_MAX) } else { (nn * 35 / 100).min(SIFT_DICT_MAX) };
                let cap = ((nn as usize) * 2).max(16).next_power_of_two();
                let mut first = vec![0i32; maxnd.max(0) as usize + 1];
                let mut slot = vec![0i32; cap];
                let nd = if maxnd > 0 { strings.codes(&mut code, &mut first, &mut slot, maxnd) } else { -1 };
                (nd, first)
            } else {
                let maxnd = (nn / 2).min(SIFT_DICT_HOT_MAX as i32);
                let mut first = vec![0i32; maxnd.max(0) as usize + 1];
                let mut slot_hot = [0i32; 2 * SIFT_DICT_HOT_MAX];
                let nd =
                    if fixed || maxnd == 0 { -1 } else { strings.codes(&mut code, &mut first, &mut slot_hot, maxnd) };
                (nd, first)
            };
            if nd > 0 {
                let (mut block_wins, mut mods) = (false, 0u16);
                if cold && (nd as u64) * DICT_TRIAL_DIV > (nn as u64) {
                    let mut dict_sb = crate::f2::storage::granule::enc::sb_zeroed();
                    let mut block_sb = crate::f2::storage::granule::enc::sb_zeroed();
                    let r = (|| {
                        sb_init(&mut dict_sb)?;
                        sb_init(&mut block_sb)?;
                        put_dict(&mut dict_sb, strings, &code, &first, nd, nn, opt)?;
                        mods = put_block(&mut block_sb, strings, nn, opt)?;
                        block_wins = (block_sb.len as u64) * 100 < (dict_sb.len as u64) * 95;
                        if block_wins {
                            sb_append_raw(s, sift_pg_base::guard::opt_slice(block_sb.data, block_sb.len as usize))
                        } else {
                            sb_append_raw(s, sift_pg_base::guard::opt_slice(dict_sb.data, dict_sb.len as usize))
                        }
                    })();
                    sb_free(&mut dict_sb);
                    sb_free(&mut block_sb);
                    r?;
                } else {
                    put_dict(s, strings, &code, &first, nd, nn, opt)?;
                }
                rf.enc |= if block_wins { SIFT_CENC_STR_BLOCK | mods } else { SIFT_CENC_DICT_CODE };
                return Ok(());
            }
        }
        if !opt.fsst.is_null() && !fixed && nn > 0 && (opt.tier == SIFT_TIER_COLD_L2 || opt.framed || opt.framed_large)
        {
            let mut part = crate::f2::storage::granule::enc::sb_zeroed();
            let mut block = crate::f2::storage::granule::enc::sb_zeroed();
            let r = (|| -> Result<bool, SiftError> {
                sb_init(&mut part)?;
                sb_init(&mut block)?;
                if put_part_fsst(&mut part, strings, nn, opt)? {
                    let mods = put_block(&mut block, strings, nn, opt)?;
                    if fsst_beats_block(part.len as usize, block.len as usize, opt.tier, (mods & SIFT_ENC_FRAMED) != 0)
                    {
                        sb_append_raw(s, sift_pg_base::guard::opt_slice(part.data, part.len as usize))?;
                        rf.enc |= SIFT_CENC_STR_FSST | SIFT_ENC_PART_DICT;
                    } else {
                        sb_append_raw(s, sift_pg_base::guard::opt_slice(block.data, block.len as usize))?;
                        rf.enc |= SIFT_CENC_STR_BLOCK | mods;
                    }
                    return Ok(true);
                }
                Ok(false)
            })();
            sb_free(&mut part);
            sb_free(&mut block);
            if r? {
                return Ok(());
            }
        } else if !opt.fsst.is_null() && !fixed && nn > 0 && put_part_fsst(s, strings, nn, opt)? {
            rf.enc |= SIFT_CENC_STR_FSST | SIFT_ENC_PART_DICT;
            return Ok(());
        }
        if fixed {
            if cold && (col.hint != SIFT_CHINT_UUID || uuid_clustered(strings)) {
                put_halves(s, strings, nn, opt)?;
                rf.enc |= SIFT_CENC_FIXED16;
            } else {
                for value in strings.values() {
                    sb_append(s, value)?;
                }
                rf.enc |= fixed16_enc(col.hint);
            }
        } else if cold {
            rf.enc |= put_cold_strs(s, strings, nn, opt)?;
        } else {
            put_inline(s, None, strings)?;
            rf.enc |= SIFT_CENC_STR_INLINE;
        }
        Ok(())
    }
}
