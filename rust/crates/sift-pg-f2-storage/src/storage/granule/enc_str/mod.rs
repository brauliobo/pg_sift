pub mod dict;
use crate::codec_policy::SiftCcPolicy;
use crate::f2::storage::abi::base::{CColIn, CPartBuf};
use crate::f2::storage::abi::granule::{
    CChunkOpts, CChunkRef, CGranulePartDict, CStringInfoData, GRANULE_FRAME_ROWS, SIFT_FSST_CHECKPOINT_MAGIC,
    SIFT_FSST_CHECKPOINT_ROWS, SIFT_FSST_SIZE, sift_f2d_gran_part_buf_zero,
};
use crate::f2::storage::abi::granule_gp::{
    CChunkSplice, CChunkSplices, CR3DictEnc, SIFT_CELL_STR, SIFT_CENC_DICT_CODE, SIFT_CENC_FIXED16,
    SIFT_CENC_INTERVAL16, SIFT_CENC_NUM128, SIFT_CENC_STR_BLOCK, SIFT_CENC_STR_FSST, SIFT_CENC_STR_INLINE,
    SIFT_CENC_STR_VIEW, SIFT_CENC_UUID16, SIFT_CHINT_AUTO, SIFT_CHINT_INTERVAL, SIFT_CHINT_NUM128, SIFT_CHINT_UUID,
    SIFT_CHINT_VIEW, SIFT_CHUNK_WIDE_STR_MIN, SIFT_DICT_PART_MAX, SIFT_ENC_FRAMED, SIFT_ENC_PART_DICT,
    SIFT_TIER_COLD_L2, col_in_xplen, sift_fsst_encode, sift_fsst_train, sift_r3_fsst_put_table_try, sift_r3_sb_char,
    tier_is_cold,
};
use crate::f2::storage::codec::blob::{SiftRsCcEncodeStrsArgs, sift_rs_cc_encode_strs};
use crate::f2::storage::common::{
    MAX_ALLOC_SIZE, invalid_err, limit_err, scope_alloc, scope_alloc_huge, scope_alloc_t, scope_free,
};
use crate::f2::storage::granule::enc::{
    cc_blob_put_impl, cc_policy_tier_impl, chunk_put_unwrapped_impl, put_cc_ints_impl, sb_append, sb_append_raw,
    sb_free, sb_init, sb_pad8,
};
use crate::f2::storage::granule::frame::sift_rs_frames_put;
use core::ffi::{c_char, c_int};
use core::ptr;
pub use dict::*;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::hash::hash_bytes;
use sift_pg_base::host_result;
const SIFT_FSST_MIN_BYTES: u64 = 4096;
const SIFT_FSST_AVG_MAX: u64 = 64;
const SIFT_FSST_MAX_PERMILLE: u32 = 800;
const SIFT_FSST_RAW_MAX: u64 = ((MAX_ALLOC_SIZE - 1) / 2) as u64;
const SIFT_DICT_MAX: c_int = 65536;
const SIFT_DICT_ENTRY_MAX: u32 = 1024;
const SIFT_DICT_HOT_MAX: usize = 256;
const DICT_TRIAL_DIV: u64 = 8;
const UUID_PROBE_ROWS: c_int = 64;
const UUID_PREFIX_MAX: usize = 8;
#[inline]
pub(crate) fn xp_len(col: &CColIn, i: usize) -> u32 {
    let xp = col_in_xplen(col);
    if xp.is_null() { 0 } else { unsafe { *xp.add(i) } }
}
#[inline]
unsafe fn slice_of<'a>(p: *const c_char, len: u32) -> &'a [u8] {
    if len == 0 || p.is_null() { &[] } else { unsafe { opt_slice(p.cast::<u8>(), len as usize) } }
}
unsafe fn cc_encode_strs_to_sb(
    out: &mut CStringInfoData,
    off: *const u32,
    bytes: *const c_char,
    n: u32,
    pol: &SiftCcPolicy,
    cdict: *const sift_abi::handles::ZstdCDict,
) -> Result<bool, SiftError> {
    let args = SiftRsCcEncodeStrsArgs { off, bytes, n, pol, scan: ptr::null_mut(), cdict };
    let blob = unsafe { sift_rs_cc_encode_strs(args) }?;
    crate::f2::storage::granule::enc::sb_append_raw(out, blob.as_ptr(), blob.len())?;
    Ok(!cdict.is_null() && !blob.is_empty())
}

#[derive(Clone, Copy)]
struct Strings<'a> {
    col: &'a CColIn,
    n: usize,
}
impl<'a> Strings<'a> {
    unsafe fn borrow(col: &'a CColIn, n: c_int) -> Self {
        Self { col, n: n as usize }
    }
    fn get(self, i: usize) -> Option<&'a [u8]> {
        assert!(i < self.n);
        unsafe {
            if !self.col.isnull.is_null() && *self.col.isnull.add(i) {
                return None;
            }
            Some(slice_of(*self.col.s.add(i), *self.col.slen.add(i)))
        }
    }
    fn values(self) -> impl Iterator<Item = &'a [u8]> {
        (0..self.n).filter_map(move |i| self.get(i))
    }
    fn order(self, first: &[c_int]) -> Vec<usize> {
        let mut order: Vec<_> = (0..first.len()).collect();
        sift_host::sort::sort_by(&mut order, &mut |&a, &b| {
            self.get(first[a] as usize).cmp(&self.get(first[b] as usize))
        });
        order
    }
    fn codes(self, code: &mut [u32], first: &mut [c_int], slot: &mut [c_int], maxnd: c_int) -> c_int {
        slot.fill(-1);
        let mut nd = 0;
        let mut k = 0;
        for i in 0..self.n {
            let Some(value) = self.get(i) else { continue };
            let mut at = hash_bytes(value) as usize & (slot.len() - 1);
            while slot[at] >= 0 {
                if self.get(first[slot[at] as usize] as usize) == Some(value) {
                    break;
                }
                at = (at + 1) & (slot.len() - 1);
            }
            if slot[at] < 0 {
                if nd >= maxnd {
                    return -1;
                }
                first[nd as usize] = i as i32;
                slot[at] = nd;
                nd += 1;
            }
            code[k] = slot[at] as u32;
            k += 1;
        }
        nd
    }
}

unsafe fn put_dict(
    s: &mut CStringInfoData,
    strings: Strings<'_>,
    code: &[u32],
    first: &[c_int],
    nd: c_int,
    nn: c_int,
    opt: &CChunkOpts,
) -> Result<(), SiftError> {
    unsafe {
        let ndu = nd as usize;
        let order = strings.order(&first[..ndu]);
        let mut rank = vec![0usize; ndu];
        for (d, &ord) in order.iter().enumerate() {
            rank[ord] = d;
        }
        let mut off = vec![0u32; ndu + 1];
        let mut bytes = crate::f2::storage::granule::enc::sb_zeroed();
        let mut blob = crate::f2::storage::granule::enc::sb_zeroed();
        let mut c = vec![0i64; nn as usize];
        let res = (|| {
            sb_init(&mut bytes)?;
            sb_init(&mut blob)?;
            for (d, &ord) in order.iter().enumerate() {
                let f = first[ord] as usize;
                sb_append(&mut bytes, strings.get(f).ok_or_else(|| invalid_err("missing string dictionary value"))?)?;
                off[d + 1] = bytes.len as u32;
            }
            let mut pol = SiftCcPolicy { mode: 0, alg: 0, level: 0, explicit_encs: 0, encs: 0, fast_decode: 0 };
            cc_policy_tier_impl(&mut pol, opt.tier, opt.alg);
            let _ = cc_encode_strs_to_sb(&mut blob, off.as_ptr(), bytes.data, nd as u32, &pol, ptr::null())?;
            let hdr: [u32; 2] = [nd as u32, 0];
            sb_append_raw(s, hdr.as_ptr().cast::<u8>(), 8)?;
            let _ = cc_blob_put_impl(s, &blob)?;
            for i in 0..nn as usize {
                c[i] = rank[code[i] as usize] as i64;
            }
            let _ = put_cc_ints_impl(s, &c, opt)?;
            Ok(())
        })();
        sb_free(&mut bytes);
        sb_free(&mut blob);
        res
    }
}
unsafe fn put_inline(
    s: &mut CStringInfoData,
    mut sp: Option<&mut CChunkSplices>,
    strings: Strings<'_>,
) -> Result<(), SiftError> {
    let mut off = 0u32;
    sb_append(s, &off.to_ne_bytes())?;
    for value in strings.values() {
        off = off.wrapping_add(value.len() as u32);
        sb_append(s, &off.to_ne_bytes())?;
    }
    for value in strings.values() {
        unsafe { chunk_bytes_impl(s, sp.as_deref_mut(), value)? };
    }
    unsafe { chunk_pad8_impl(s, sp) }
}
unsafe fn put_block_frames(
    s: &mut CStringInfoData,
    nn: c_int,
    offsets: &[u32],
    bytes: &[u8],
    pol: &SiftCcPolicy,
) -> Result<(), SiftError> {
    unsafe {
        sift_rs_frames_put(s, nn, |frame, first, count| {
            let start = first as usize;
            let base = offsets[start];
            let off: Vec<_> = offsets[start..=start + count as usize].iter().map(|v| v - base).collect();
            let mut blob = crate::f2::storage::granule::enc::sb_zeroed();
            sb_init(&mut blob)?;
            let result = cc_encode_strs_to_sb(
                &mut blob,
                off.as_ptr(),
                bytes[base as usize..].as_ptr().cast(),
                count as u32,
                pol,
                ptr::null(),
            )
            .and_then(|_| cc_blob_put_impl(frame, &blob).map(|_| ()));
            sb_free(&mut blob);
            result
        })
    }
}
unsafe fn put_block(
    s: &mut CStringInfoData,
    strings: Strings<'_>,
    nn: c_int,
    opt: &CChunkOpts,
) -> Result<u16, SiftError> {
    unsafe {
        let mut off = vec![0u32; nn as usize + 1];
        let mut total = 0u64;
        for (k, value) in strings.values().enumerate() {
            total += value.len() as u64;
            off[k + 1] = total as u32;
        }
        let max_ok = if opt.framed { total <= u32::MAX as u64 } else { total < MAX_ALLOC_SIZE as u64 };
        if !max_ok {
            return Err(invalid_err(format!("string block has {total} bytes")));
        }
        let alloc_sz = (total as usize).max(1);
        let bytes = if opt.framed && total >= MAX_ALLOC_SIZE as u64 {
            scope_alloc_huge(alloc_sz)?.cast::<c_char>()
        } else {
            scope_alloc(alloc_sz, false)?.cast::<c_char>()
        };
        for (&start, value) in off.iter().zip(strings.values()) {
            sift_pg_base::guard::copy_opt(value.as_ptr(), bytes.cast::<u8>().add(start as usize), value.len());
        }
        let data = opt_slice(bytes.cast::<u8>(), total as usize);
        let mut pol = SiftCcPolicy { mode: 0, alg: 0, level: 0, explicit_encs: 0, encs: 0, fast_decode: 0 };
        cc_policy_tier_impl(&mut pol, opt.tier, opt.alg);
        let res: Result<u16, SiftError> = (|| {
            if opt.framed {
                put_block_frames(s, nn, &off, data, &pol)?;
                return Ok(SIFT_ENC_FRAMED);
            }
            let mut blob = CStringInfoData { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0, pad: 0 };
            sb_init(&mut blob)?;
            let mut mods = 0u16;
            let r2: Result<u16, SiftError> = (|| {
                let _ =
                    cc_encode_strs_to_sb(&mut blob, off.as_ptr(), bytes.cast_const(), nn as u32, &pol, ptr::null())?;
                if !opt.cdict.is_null() {
                    let mut zblob = CStringInfoData { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0, pad: 0 };
                    sb_init(&mut zblob)?;
                    let zr =
                        cc_encode_strs_to_sb(&mut zblob, off.as_ptr(), bytes.cast_const(), nn as u32, &pol, opt.cdict);
                    match zr {
                        Ok(used) if used && zblob.len < blob.len => {
                            sb_free(&mut blob);
                            blob = zblob;
                            mods = SIFT_ENC_PART_DICT;
                        }
                        Ok(_) => sb_free(&mut zblob),
                        Err(e) => {
                            sb_free(&mut zblob);
                            return Err(e);
                        }
                    }
                }
                if opt.framed_large && nn >= (GRANULE_FRAME_ROWS * 2) as i32 && total >= 16384 {
                    let mut framed = CStringInfoData { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0, pad: 0 };
                    sb_init(&mut framed)?;
                    let result = put_block_frames(&mut framed, nn, &off, data, &pol);
                    if let Err(error) = result {
                        sb_free(&mut framed);
                        return Err(error);
                    }
                    if (framed.len as u64) * 100 <= ((blob.len as u64) + 8) * 115 {
                        let ar = sb_append_raw(s, framed.data.cast::<u8>(), framed.len as usize);
                        sb_free(&mut framed);
                        ar?;
                        return Ok(SIFT_ENC_FRAMED);
                    }
                    sb_free(&mut framed);
                }
                let _ = cc_blob_put_impl(s, &blob)?;
                Ok(mods)
            })();
            sb_free(&mut blob);
            r2
        })();
        scope_free(bytes);
        res
    }
}
fn put_fsst_payload(
    s: &mut CStringInfoData,
    hdr: [u32; 2],
    coded: &[i64],
    enc: &[u8],
    nn: c_int,
    opt: &CChunkOpts,
) -> Result<(), SiftError> {
    sb_append_raw(s, hdr.as_ptr().cast::<u8>(), 8)?;
    let _ = put_cc_ints_impl(s, coded, opt)?;
    sb_append(s, enc)?;
    unsafe { host_result!(sift_r3_sb_char(s, 0)) }?;
    sb_pad8(s)?;
    if (nn as u32) > SIFT_FSST_CHECKPOINT_ROWS {
        let magic = SIFT_FSST_CHECKPOINT_MAGIC;
        sb_append(s, &magic.to_ne_bytes())?;
        let mut at = 0u32;
        for (k, &cl) in coded.iter().enumerate().take(nn as usize) {
            if k > 0 && (k as u32).is_multiple_of(SIFT_FSST_CHECKPOINT_ROWS) {
                sb_append(s, &at.to_ne_bytes())?;
            }
            at = at.wrapping_add(cl as u32);
        }
        sb_pad8(s)?;
    }
    Ok(())
}
unsafe fn put_fsst(
    s: &mut CStringInfoData,
    strings: Strings<'_>,
    nn: c_int,
    opt: &CChunkOpts,
) -> Result<bool, SiftError> {
    unsafe {
        let mut p = vec![ptr::null::<c_char>(); nn as usize];
        let mut len = vec![0u32; nn as usize];
        let mut raw = 0u64;
        for (k, value) in strings.values().enumerate() {
            p[k] = value.as_ptr().cast();
            len[k] = value.len() as u32;
            raw += value.len() as u64;
        }
        if raw < SIFT_FSST_MIN_BYTES || raw >= SIFT_FSST_AVG_MAX * (nn as u64) {
            return Ok(false);
        }
        let t = scope_alloc(SIFT_FSST_SIZE, false)?;
        let mut permille = 0u32;
        sift_fsst_train(t.cast(), p.as_ptr(), len.as_ptr(), nn, &mut permille);
        if permille > SIFT_FSST_MAX_PERMILLE {
            scope_free(t);
            return Ok(false);
        }
        let enc = match scope_alloc(2 * raw as usize + 1, false) {
            Ok(e) => e.cast::<u8>(),
            Err(e) => {
                scope_free(t);
                return Err(e);
            }
        };
        let mut coded = vec![0i64; nn as usize];
        let mut total = 0u32;
        for idx in 0..nn as usize {
            let cl = sift_fsst_encode(t.cast(), p[idx], len[idx], enc.add(total as usize));
            coded[idx] = cl as i64;
            total += cl;
        }
        let r = (|| {
            host_result!(sift_r3_fsst_put_table_try(s, t.cast()))?;
            put_fsst_payload(s, [raw as u32, total], &coded, opt_slice(enc, total as usize), nn, opt)
        })();
        scope_free(enc);
        scope_free(t);
        r?;
        Ok(true)
    }
}
#[inline]
pub(crate) fn fsst_beats_block(fsst_len: usize, block_len: usize, tier: c_int, block_framed: bool) -> bool {
    if tier == SIFT_TIER_COLD_L2 {
        if block_framed { (fsst_len as u64) * 100 <= (block_len as u64) * 105 } else { fsst_len <= block_len }
    } else {
        block_len * 4 > fsst_len * 3
    }
}
unsafe fn put_cold_strs(
    s: &mut CStringInfoData,
    strings: Strings<'_>,
    nn: c_int,
    opt: &CChunkOpts,
) -> Result<u16, SiftError> {
    let mut block = crate::f2::storage::granule::enc::sb_zeroed();
    let mut fsst = crate::f2::storage::granule::enc::sb_zeroed();
    let r = (|| {
        sb_init(&mut block)?;
        sb_init(&mut fsst)?;
        let mods = unsafe { put_block(&mut block, strings, nn, opt)? };
        let use_fsst = opt.alg >= 0
            && unsafe { put_fsst(&mut fsst, strings, nn, opt)? }
            && fsst_beats_block(fsst.len as usize, block.len as usize, opt.tier, (mods & SIFT_ENC_FRAMED) != 0);
        if use_fsst {
            sb_append_raw(s, fsst.data.cast::<u8>(), fsst.len as usize)?;
            Ok(SIFT_CENC_STR_FSST)
        } else {
            sb_append_raw(s, block.data.cast::<u8>(), block.len as usize)?;
            Ok(SIFT_CENC_STR_BLOCK | mods)
        }
    })();
    sb_free(&mut block);
    sb_free(&mut fsst);
    r
}
unsafe fn put_part_fsst(
    s: &mut CStringInfoData,
    strings: Strings<'_>,
    nn: c_int,
    opt: &CChunkOpts,
) -> Result<bool, SiftError> {
    unsafe {
        let raw: u64 = strings.values().map(|v| v.len() as u64).sum();
        if raw > SIFT_FSST_RAW_MAX {
            return Ok(false);
        }
        let mut coded = vec![0i64; nn as usize];
        let enc = scope_alloc(2 * raw as usize + 1, false)?.cast::<u8>();
        let mut total = 0u32;
        for (k, value) in strings.values().enumerate() {
            let cl =
                sift_fsst_encode(opt.fsst.cast(), value.as_ptr().cast(), value.len() as u32, enc.add(total as usize));
            coded[k] = cl as i64;
            total += cl;
        }
        let pays = (total as u64) * 100 <= raw * 92;
        let r = if pays {
            put_fsst_payload(s, [raw as u32, total], &coded, opt_slice(enc, total as usize), nn, opt)
        } else {
            Ok(())
        };
        scope_free(enc);
        r?;
        Ok(pays)
    }
}
fn put_view(s: &mut CStringInfoData, strings: Strings<'_>, nn: c_int) -> Result<(), SiftError> {
    let mut views = vec![0u8; nn as usize * 16];
    let mut heap = crate::f2::storage::granule::enc::sb_zeroed();
    sb_init(&mut heap)?;
    let result = (|| {
        for (dst, value) in views.chunks_exact_mut(16).zip(strings.values()) {
            dst[..4].copy_from_slice(&(value.len() as u32).to_ne_bytes());
            if value.len() <= 12 {
                dst[4..4 + value.len()].copy_from_slice(value);
            } else {
                dst[4..8].copy_from_slice(&value[..4]);
                dst[8..].copy_from_slice(&(heap.len as u64).to_ne_bytes());
                sb_append(&mut heap, value)?;
            }
        }
        sb_append(s, &views)?;
        sb_append_raw(s, heap.data.cast(), heap.len as usize)?;
        sb_pad8(s)
    })();
    sb_free(&mut heap);
    result
}
#[inline]
pub(crate) fn fixed16_enc(hint: u8) -> u16 {
    match hint {
        SIFT_CHINT_UUID => SIFT_CENC_UUID16,
        SIFT_CHINT_NUM128 => SIFT_CENC_NUM128,
        _ => SIFT_CENC_INTERVAL16,
    }
}
fn put_halves(s: &mut CStringInfoData, strings: Strings<'_>, nn: c_int, opt: &CChunkOpts) -> Result<(), SiftError> {
    let mut lane = vec![0i64; nn as usize];
    for start in [0, 8] {
        for (dst, value) in lane.iter_mut().zip(strings.values()) {
            *dst = sift_abi::bytes::i64_at(value, start);
        }
        put_cc_ints_impl(s, &lane, opt)?;
    }
    Ok(())
}
fn uuid_clustered(strings: Strings<'_>) -> bool {
    let mut seen = [0u32; UUID_PREFIX_MAX];
    let mut ns = 0;
    let step = (strings.n / UUID_PROBE_ROWS as usize).max(1);
    for row in (0..strings.n).step_by(step).filter_map(|i| strings.get(i)).take(UUID_PROBE_ROWS as usize) {
        let top = sift_abi::bytes::u32_at(row, 0);
        if !seen[..ns].contains(&top) {
            if ns == UUID_PREFIX_MAX {
                return false;
            }
            seen[ns] = top;
            ns += 1;
        }
    }
    ns > 0
}
