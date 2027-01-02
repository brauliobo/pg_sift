use crate::col::dict::{DICT_MINCAP, SiftCDictC, sift_cdict_plain_valid};
use crate::col::dict_ser::{
    DICT_BLOCK, DICT_BLOCK_HEAD, DICT_BLOCK_RAW_MAX, DICT_BLOCKS, DICT_FLAGS, DICT_HASHED, DICT_HEAD, DICT_HEAD_LOOKUP,
    DICT_LOOKUP, DICT_LOOKUP_COUNT, DICT_PERM_PACKED, DICT_PLAIN, DICT_STRS, count_head, count_nb, hash_slots,
    perm_bits, perm_bytes, unpack_u32_bit,
};
use crate::host_helpers::{host_alloc, host_free, write_err};
use core::ptr;
use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_codec::decode_strs;
use sift_col_api::format::SIFT_COL_DICT_MAX_ENTRY;
use sift_pg_base::c::CAbiHost;
use sift_pg_base::colz;
pub(super) struct ParsedDict<'a>(&'a mut SiftCDictC);

impl Drop for ParsedDict<'_> {
    fn drop(&mut self) {
        unsafe {
            host_free(self.0.sorted);
            host_free(self.0.bytes);
            host_free(self.0.off);
            host_free(self.0);
        }
    }
}
impl<'a> ParsedDict<'a> {
    pub(super) fn new(mcxt: Option<&'a HostMemCtx>, n: u32, nbytes: usize) -> Option<Self> {
        unsafe {
            let cx = mcxt.map_or(ptr::null_mut(), HostMemCtx::as_ptr);
            let dict = Self(host_alloc(cx, size_of::<SiftCDictC>(), 8, true).cast::<SiftCDictC>().as_mut()?);
            let d = &mut *dict.0;
            d.mcxt = cx;
            d.n = n;
            d.cap = n.max(DICT_MINCAP);
            d.off = host_alloc(cx, (d.cap as usize + 1) * 4, 4, true).cast();
            d.nbytes = nbytes;
            d.bytescap = nbytes.max(256);
            d.bytes = host_alloc(cx, d.bytescap, 1, false);
            (!d.off.is_null() && !d.bytes.is_null()).then_some(dict)
        }
    }
    pub(super) fn into_mut(self) -> &'a mut SiftCDictC {
        let data = ptr::from_mut(self.0);
        core::mem::forget(self);
        unsafe { &mut *data }
    }
    fn finish(self) -> Option<&'a mut SiftCDictC> {
        sift_cdict_plain_valid(self.0).then(|| self.into_mut())
    }
}
fn parse_blocks<'a>(
    mcxt: Option<&'a HostMemCtx>,
    p: &[u8],
    form_raw: u32,
) -> Result<Option<(ParsedDict<'a>, usize)>, &'static str> {
    unsafe {
        let hashed = (form_raw & DICT_HASHED) != 0;
        let packed = (form_raw & DICT_PERM_PACKED) != 0;
        let form = form_raw & !DICT_FLAGS;
        if p.len() < DICT_HEAD_LOOKUP {
            return Ok(None);
        }
        let n = u32::from_le_bytes([p[4], p[5], p[6], p[7]]);
        let fixed = u32::from_le_bytes([p[8], p[9], p[10], p[11]]);
        let nbytes = u32::from_le_bytes([p[12], p[13], p[14], p[15]]);
        if n == 0
            || (fixed as usize) > SIFT_COL_DICT_MAX_ENTRY
            || (fixed != 0 && u64::from(n) * u64::from(fixed) != u64::from(nbytes))
        {
            return Ok(None);
        }
        let nblk = n.div_ceil(DICT_BLOCK as u32) as usize;
        let blk0 = (DICT_HEAD_LOOKUP as u64) + ((nblk as u64) + 1) * 4;
        if blk0 > p.len() as u64 {
            return Ok(None);
        }
        let mut boff = Vec::with_capacity(nblk + 1);
        for i in 0..=nblk {
            let o = DICT_HEAD_LOOKUP + i * 4;
            boff.push(u32::from_le_bytes([p[o], p[o + 1], p[o + 2], p[o + 3]]));
        }
        let mut total = blk0 + u64::from(boff[nblk]);
        if packed && form != DICT_LOOKUP && form != DICT_LOOKUP_COUNT {
            return Ok(None);
        }
        if form == DICT_LOOKUP || form == DICT_LOOKUP_COUNT {
            total = total.div_ceil(4) * 4 + perm_bytes(n, if packed { perm_bits(n) } else { 0 });
        }
        let perm_end = total;
        if form == DICT_LOOKUP_COUNT {
            if total + count_head(n) > p.len() as u64 {
                return Ok(None);
            }
            let last_off = (total + 8 * u64::from(count_nb(n)) + 4) as usize;
            let last = u32::from_le_bytes([p[last_off], p[last_off + 1], p[last_off + 2], p[last_off + 3]]);
            total += count_head(n) + u64::from(last);
        }
        if hashed {
            if form == DICT_BLOCKS {
                total = total.div_ceil(4) * 4;
            }
            total += u64::from(hash_slots(n)) * 4;
        }
        if boff[0] != 0 || blk0 + u64::from(boff[nblk]) > p.len() as u64 || total > p.len() as u64 {
            return Ok(None);
        }
        for b in 0..nblk {
            if boff[b + 1] < boff[b] || (boff[b + 1] - boff[b]) < DICT_BLOCK_HEAD as u32 || boff[b + 1] > boff[nblk] {
                return Ok(None);
            }
        }
        let Some(dict) = ParsedDict::new(mcxt, n, nbytes as usize) else {
            return Ok(None);
        };
        let mut raw = vec![0u8; DICT_BLOCK_RAW_MAX];
        let off_slice = sift_pg_base::guard::opt_slice_mut(dict.0.off, (n as usize) + 1);
        let (mut pos, mut ok) = (0usize, true);
        for b in 0..nblk {
            if !ok {
                break;
            }
            let lo = b * DICT_BLOCK;
            let cnt = DICT_BLOCK.min(n as usize - lo);
            let h_off = (blk0 as usize) + (boff[b] as usize);
            let clen = (boff[b + 1] - boff[b]) as usize - DICT_BLOCK_HEAD;
            let alg = p[h_off];
            let rawlen = usize::from(p[h_off + 2]) | (usize::from(p[h_off + 3]) << 8);
            let src_comp = &p[h_off + DICT_BLOCK_HEAD..h_off + DICT_BLOCK_HEAD + clen];
            let src_slice: &[u8];
            if rawlen > DICT_BLOCK_RAW_MAX {
                ok = false;
                src_slice = &[];
            } else if alg == 0 {
                ok = clen == rawlen;
                src_slice = src_comp;
            } else if alg == SIFT_CC_ALG_ZSTD || alg == SIFT_CC_ALG_LZ4 {
                if !colz::available(alg) {
                    let msg = if alg == SIFT_CC_ALG_ZSTD {
                        "dictionary block requires zstd compression"
                    } else {
                        "dictionary block requires LZ4 compression"
                    };
                    return Err(msg);
                }
                ok = colz::decompress(alg, &src_comp[..clen], &mut raw[..rawlen]).is_ok();
                src_slice = &raw[..rawlen];
            } else {
                ok = false;
                src_slice = &[];
            }
            if ok {
                let (payload, sum) = if fixed != 0 {
                    if rawlen != cnt * (fixed as usize) {
                        ok = false;
                        (&[][..], 0usize)
                    } else {
                        for (i, slot) in off_slice[lo..lo + cnt].iter_mut().enumerate() {
                            *slot = (pos + i * (fixed as usize)) as u32;
                        }
                        (src_slice, rawlen)
                    }
                } else if rawlen < cnt {
                    ok = false;
                    (&[][..], 0usize)
                } else {
                    let mut sum = 0usize;
                    for (slot, &l) in off_slice[lo..lo + cnt].iter_mut().zip(&src_slice[..cnt]) {
                        *slot = (pos + sum) as u32;
                        sum += usize::from(l);
                    }
                    if sum != rawlen - cnt {
                        ok = false;
                    }
                    (&src_slice[cnt..cnt + sum.min(rawlen - cnt)], sum)
                };
                if ok && pos + sum <= nbytes as usize {
                    if sum > 0 {
                        sift_pg_base::guard::write_slice(dict.0.bytes.add(pos), payload);
                    }
                    pos += sum;
                } else {
                    ok = false;
                }
            }
        }
        if !ok || pos != nbytes as usize {
            return Ok(None);
        }
        off_slice[n as usize] = pos as u32;
        let d = &mut *dict.0;
        d.blocked = true;
        if form == DICT_BLOCKS {
            return Ok(Some((dict, total as usize)));
        }
        d.stored_order = true;
        d.sorted = host_alloc(d.mcxt, (n as usize) * 4, 4, false).cast();
        if d.sorted.is_null() {
            return Ok(None);
        }
        if packed {
            let bits = perm_bits(n);
            let bperm = perm_bytes(n, bits) as usize;
            let start = (perm_end as usize) - bperm;
            let perm_slice = &p[start..start + bperm];
            for i in 0..(n as usize) {
                let code = unpack_u32_bit(perm_slice, (i as u64) * u64::from(bits), bits);
                if code >= n {
                    return Ok(None);
                }
                *d.sorted.add(i) = code;
            }
        } else {
            let bperm = (n as usize) * 4;
            let start = (perm_end as usize) - bperm;
            for i in 0..(n as usize) {
                let o = start + i * 4;
                let code = u32::from_le_bytes([p[o], p[o + 1], p[o + 2], p[o + 3]]);
                if code >= n {
                    return Ok(None);
                }
                *d.sorted.add(i) = code;
            }
        }
        Ok(Some((dict, total as usize)))
    }
}
pub unsafe extern "C" fn sift_rs_cdict_parse(
    mcxt: *mut HostMemCtx,
    data: *const u8,
    len: usize,
    used: *mut usize,
    err: *mut SiftErrBuf,
) -> *mut SiftCDictC {
    unsafe {
        let mcxt = mcxt.as_ref();
        if data.is_null() || len < DICT_HEAD {
            return ptr::null_mut();
        }
        let p = sift_pg_base::guard::opt_slice(data.cast::<u8>(), len);
        let form_raw = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
        let n = u32::from_le_bytes([p[4], p[5], p[6], p[7]]);
        let base_form = form_raw & !DICT_FLAGS;
        if matches!(base_form, DICT_LOOKUP | DICT_LOOKUP_COUNT | DICT_BLOCKS) {
            return match parse_blocks(mcxt, p, form_raw) {
                Ok(Some((dict, size))) => {
                    sift_pg_base::guard::write_opt(used, size);
                    dict.finish().map_or(ptr::null_mut(), ptr::from_mut)
                }
                Ok(None) => ptr::null_mut(),
                Err(msg) => {
                    write_err(
                        err.as_mut(),
                        SiftStatus::ErrUnsupported,
                        msg,
                        "",
                        "Rebuild pg_sift with liblz4/libzstd support.",
                    );
                    ptr::null_mut()
                }
            };
        }
        let body = &p[DICT_HEAD..];
        if form_raw == DICT_STRS {
            let (offs_v, bytes_v) = match decode_strs(body, n, &CAbiHost) {
                Ok(v) => v,
                Err(e) => {
                    sift_pg_base::guard::write_error(err, &e);
                    return ptr::null_mut();
                }
            };
            let Some(offsets) = offs_v.get(..=n as usize) else { return ptr::null_mut() };
            let Some(&end) = offsets.last() else { return ptr::null_mut() };
            let Some(bytes) = bytes_v.get(..end as usize) else { return ptr::null_mut() };
            let Some(dict) = ParsedDict::new(mcxt, n, bytes.len()) else { return ptr::null_mut() };
            sift_pg_base::guard::write_slice(dict.0.off, offsets);
            sift_pg_base::guard::write_slice(dict.0.bytes, bytes);
            sift_pg_base::guard::write_opt(used, len);
            return dict.finish().map_or(ptr::null_mut(), ptr::from_mut);
        }
        if form_raw != DICT_PLAIN {
            return ptr::null_mut();
        }
        let Some((offsets, data)) = body.split_at_checked(4 * (n as usize + 1)) else { return ptr::null_mut() };
        let Some(end) = offsets.last_chunk::<4>() else { return ptr::null_mut() };
        let Some(bytes) = data.get(..u32::from_le_bytes(*end) as usize) else { return ptr::null_mut() };
        let Some(dict) = ParsedDict::new(mcxt, n, bytes.len()) else { return ptr::null_mut() };
        sift_pg_base::guard::write_slice(dict.0.off.cast::<u8>(), offsets);
        sift_pg_base::guard::write_slice(dict.0.bytes, bytes);
        sift_pg_base::guard::write_opt(used, DICT_HEAD + offsets.len() + bytes.len());
        dict.finish().map_or(ptr::null_mut(), ptr::from_mut)
    }
}
