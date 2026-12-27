//! Format 1 segment dictionary loader and lazy lookup setup (`src/col/f1/seg/dict.c` part 1).

use crate::pg::mcxt::host_mcxt_delete;
use core::ffi::{c_char, c_int};
use core::mem::{offset_of, size_of};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_host::SiftError;

use crate::abi::bm::{DICTS_MAGIC, SIFT_COL_MAX_COLS, SIFT_SEC_DICT};
use crate::host::{sift_cseg_bisect, sift_cseg_bisect_find};
use crate::seg::seg_core::seg_read_impl;
use crate::seg::seg_points_read::seg_points_read_impl;
use crate::seg::vers_live::{sift_rs_cseg_look_block, sift_rs_seg_dict_ref_load};
use crate::seg::{
    DICT_BLOCK, DictLookC, DictLookHeadC, SIFT_COL_DICT_MAX_ENTRY, SiftCBisectC, SiftColSegmentC,
    ckeyed_get, head_cached, seg_corrupt, seg_sec_ref,
};
use crate::table::col::api::SIFT_COLS_STR;
use crate::table::col::dict::{
    SiftCDictC, sift_cdict_plain_begin, sift_cdict_plain_bytes, sift_cdict_plain_valid,
};
use crate::table::col::dict_parse::sift_rs_cdict_parse;
use crate::table::host_helpers::host_alloc;

pub(crate) use crate::consts::{DICT_BLOCKS, DICT_LOOKUP, DICT_LOOKUP_COUNT};
pub(crate) use crate::table::col::dict_ser::DICT_PLAIN;
pub const DICT_REF: u32 = 5;
pub(crate) use crate::table::col::dict_ser::{
    DICT_FLAGS, DICT_HASHED, DICT_HEAD, DICT_HEAD_LOOKUP, DICT_PERM_PACKED, DICT_TSIG_MAGIC,
};
pub const DICT_TSIG_HEAD: u64 = 8;
pub(crate) use crate::table::col::dict_ser::{DICT_TSIG_HI_LG, DICT_TSIG_LO_LG};
pub const BISECT_MIN: u32 = 2048;
pub const DICT_STREAM_PARSE_MAX: usize = 1usize << 20;
pub const DICT_LAZY_RATIO: u64 = 16;
pub const DICT_LAZY_LOADS: u64 = 8;

#[inline]
pub(crate) fn dict_count_nb(n: u32) -> u32 {
    n.div_ceil(DICT_BLOCK as u32)
}

#[inline]
pub(crate) fn dict_count_head(n: u32) -> u64 {
    let nb = u64::from(dict_count_nb(n));
    8 * (nb + 1) + nb.div_ceil(4) * 4
}

#[inline]
pub(crate) fn cdict_perm_bits(n: u32) -> u32 {
    if n <= 1 {
        1
    } else {
        32 - (n - 1).leading_zeros()
    }
}

#[inline]
pub(crate) fn cdict_perm_bytes(n: u32, bits: u32) -> u64 {
    if bits == 0 {
        u64::from(n) * 4
    } else {
        (u64::from(n) * u64::from(bits)).div_ceil(8).div_ceil(4) * 4
    }
}

#[inline]
pub(crate) fn cdict_hash_slots(n: u32) -> u32 {
    n + n / 4 + 8
}

#[inline]
pub(crate) fn cdict_hash_cb(n: u32) -> u32 {
    let mut b = 1u32;
    while (1u64 << b) <= u64::from(n) {
        b += 1;
    }
    b
}

#[inline]
pub(crate) fn cdict_hash_pos(h: u64, ns: u32) -> u32 {
    (((h >> 32) * u64::from(ns)) >> 32) as u32
}

#[inline]
pub(crate) fn cdict_hash_slot(h: u64, cb: u32, code: u32) -> u32 {
    let fp = (h as u32) & (u32::MAX >> cb);
    (fp << cb) | (code + 1)
}

pub(crate) use crate::leaf::segment_callbacks::sift_r3_set_lazy_view;
use crate::leaf::segment_callbacks::{sift_r3_dict_cached, sift_r3_set_dict_look};

#[cfg(feature = "testing")]
pub(crate) use crate::host::sift_stream_dict_count;

pub(crate) unsafe fn seg_dict_region(
    seg: *mut SiftColSegmentC,
    col: c_int,
) -> Result<(u64, u64), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _ = seg_points_read_impl(seg)?;
        let s = &*seg;
        let (sec, ncols) = (*seg_sec_ref(s, SIFT_SEC_DICT), (*s.schema).ncols as usize);
        let mut next = (*s.priv_ptr).dict_end;
        let mut hdr = [0u32; 2];
        seg_read_impl(seg, sec.off, 8, hdr.as_mut_ptr().cast())?;
        if hdr[0] != DICTS_MAGIC || hdr[1] != (ncols as u32) {
            return Err(seg_corrupt(format!(
                "DICTS section starts with 0x{:08x}, {} leaves.",
                hdr[0], hdr[1]
            )));
        }
        let mut tab = [0u64; SIFT_COL_MAX_COLS];
        seg_read_impl(seg, sec.off + 8, ncols * 8, tab.as_mut_ptr().cast())?;
        let off = tab[col as usize];
        for &t in tab.iter().take(ncols) {
            if t > off && t < next {
                next = t;
            }
        }
        if off == 0 || off >= sec.len {
            return Err(seg_corrupt(format!("Leaf {col} has no dictionary.")));
        }
        Ok((off, next - off))
    }
}

pub(crate) unsafe fn dict_load_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
    mcxt: *mut HostMemCtx,
) -> Result<*mut SiftCDictC, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (off, len) = seg_dict_region(seg, col)?;
        let at = seg_sec_ref(&*seg, SIFT_SEC_DICT).off + off;
        if len >= DICT_HEAD as u64 {
            let mut head = [0u32; 2];
            seg_read_impl(seg, at, 8, head.as_mut_ptr().cast())?;
            if head[0] == DICT_REF {
                let mut d = ptr::null_mut();
                sift_rs_seg_dict_ref_load(seg, col, at, len, mcxt, &mut d)?;
                return Ok(d);
            }
            if head[0] == DICT_PLAIN && (len - DICT_HEAD as u64) / 4 > u64::from(head[1]) {
                let d = sift_cdict_plain_begin(mcxt, head[1]);
                let off_bytes = (head[1] as usize + 1) * 4;
                seg_read_impl(seg, at + DICT_HEAD as u64, off_bytes, (*d).off.cast())?;
                if !sift_cdict_plain_bytes(d, mcxt, len - DICT_HEAD as u64 - (off_bytes as u64)) {
                    return Err(seg_corrupt(format!(
                        "The dictionary of leaf {col} is malformed."
                    )));
                }
                let nbytes = (*d).nbytes;

                seg_read_impl(
                    seg,
                    at + DICT_HEAD as u64 + (off_bytes as u64),
                    nbytes,
                    (*d).bytes,
                )?;
                if !sift_cdict_plain_valid(d) {
                    return Err(seg_corrupt(format!(
                        "The dictionary of leaf {col} is malformed."
                    )));
                }
                return Ok(d);
            }
        }
        let mut data = vec![0u8; len as usize];
        seg_read_impl(seg, at, len as usize, data.as_mut_ptr())?;
        let mut used = 0usize;
        let mut eb = SiftErrBuf::zeroed();
        let d = sift_rs_cdict_parse(mcxt, data.as_ptr().cast(), len as usize, &mut used, &mut eb);
        if d.is_null() {
            return Err(seg_corrupt(format!(
                "The dictionary of leaf {col} is malformed."
            )));
        }
        Ok(d)
    }
}

pub(crate) unsafe fn cseg_dict_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
) -> Result<*mut SiftCDictC, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &*seg;
        if (*(*s.schema).cols.add(col as usize)).store != SIFT_COLS_STR {
            return Ok(ptr::null_mut());
        }
        let pv = &mut *s.priv_ptr;
        let slot = pv.dict.add(col as usize);
        if (*slot).is_null() {
            let d = sift_r3_dict_cached(seg, col)?;
            *slot = d;
        }
        Ok(*slot)
    }
}

pub(crate) unsafe fn cseg_dict_release_impl(seg: *mut SiftColSegmentC) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &*seg;
        let (ncols, pv) = ((*s.schema).ncols as usize, &mut *s.priv_ptr);
        for col in 0..ncols {
            let cx = *pv.stream_cx.add(col);
            if !cx.is_null() {
                host_mcxt_delete(cx)?;

                *pv.stream_cx.add(col) = ptr::null_mut();
                *pv.dict.add(col) = ptr::null_mut();

                #[cfg(feature = "testing")]
                sift_stream_dict_count(-1);
            }
        }
        Ok(())
    }
}

pub(crate) unsafe fn look_code_str_impl(
    l: *mut DictLookC,
    code: u32,
    len_out: *mut u32,
    buf: *mut c_char,
) -> Result<*const c_char, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let lr = &mut *l;
        if code >= lr.n {
            return Err(seg_corrupt(format!(
                "Code {code} is beyond the {} strings of the dictionary of leaf {}.",
                lr.n, lr.col
            )));
        }
        if lr.blocked {
            let blk = code / (DICT_BLOCK as u32);
            let i = (code % (DICT_BLOCK as u32)) as usize;
            if lr.blkno != blk {
                sift_rs_cseg_look_block(l, blk)?;
            }
            let s0 = usize::from(lr.blkoff[i]);
            let slen = usize::from(lr.blkoff[i + 1] - lr.blkoff[i]);

            *len_out = slen as u32;
            ptr::copy_nonoverlapping(lr.blkraw.as_ptr().add(s0), buf.cast::<u8>(), slen);

            return Ok(buf);
        }
        let (slen, at) = if lr.fixed != 0 {
            (
                lr.fixed,
                lr.bytes_at + u64::from(code) * u64::from(lr.fixed),
            )
        } else {
            let mut o = [0u32; 2];

            seg_read_impl(
                lr.seg,
                lr.offs_at + u64::from(code) * 4,
                8,
                o.as_mut_ptr().cast(),
            )?;
            if o[1] < o[0]
                || o[1] > lr.nbytes
                || ((o[1] - o[0]) as usize) > SIFT_COL_DICT_MAX_ENTRY as usize
            {
                return Err(seg_corrupt(format!(
                    "The dictionary of leaf {} is malformed.",
                    lr.col
                )));
            }
            (o[1] - o[0], lr.bytes_at + u64::from(o[0]))
        };

        *len_out = slen;
        seg_read_impl(lr.seg, at, slen as usize, buf.cast::<u8>())?;

        Ok(buf)
    }
}

pub(crate) unsafe fn cseg_dict_perm_read_impl(
    l: *const DictLookC,
    from: u32,
    k: u32,
    codes: *mut u32,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let lr = &*l;
        if lr.perm_bits == 0 {
            return seg_read_impl(
                lr.seg,
                lr.perm_at + u64::from(from) * 4,
                (k as usize) * 4,
                codes.cast(),
            );
        }
        let bit = u64::from(from) * u64::from(lr.perm_bits);
        let nb = ((bit & 7) + u64::from(k) * u64::from(lr.perm_bits)).div_ceil(8) as usize;
        let mut buf = vec![0u8; nb];
        seg_read_impl(lr.seg, lr.perm_at + (bit >> 3), nb, buf.as_mut_ptr())?;
        let sh0 = (bit & 7) as usize;
        let bits = lr.perm_bits;
        for i in 0..(k as usize) {
            *codes.add(i) = ckeyed_get(&buf, sh0 + i * (bits as usize), bits);
        }
        Ok(())
    }
}

fn seg_look_alloc(seg: &mut SiftColSegmentC) -> *mut DictLookC {
    // SAFETY: allocates `DictLookC` in `seg.mcxt` aligned to 128 bytes and zeroes prefix before `blkoff`.
    unsafe {
        let l: *mut DictLookC = host_alloc(seg.mcxt, size_of::<DictLookC>(), 128, false).cast();
        ptr::write_bytes(l.cast::<u8>(), 0, offset_of!(DictLookC, blkoff));
        l
    }
}

unsafe fn look_sig(l: *mut DictLookC, off: u64, len: u64, end: u64) -> Result<(), SiftError> {
    // SAFETY: `l` is valid.
    let lr = unsafe { &mut *l };
    let at = off + (end - off).div_ceil(8) * 8;
    if at + DICT_TSIG_HEAD > off + len {
        return Ok(());
    }
    let mut hdr = [0u32; 2];
    // SAFETY: reads 8-byte tsig header.
    unsafe { seg_read_impl(lr.seg, at, 8, hdr.as_mut_ptr().cast())? };
    if hdr[0] != DICT_TSIG_MAGIC {
        return Ok(());
    }
    let nblk = u64::from(lr.n).div_ceil(DICT_BLOCK as u64);
    if hdr[1] < DICT_TSIG_LO_LG
        || hdr[1] > DICT_TSIG_HI_LG
        || at + DICT_TSIG_HEAD + nblk * u64::from((1u32 << hdr[1]) / 8) > off + len
    {
        return Err(seg_corrupt(format!(
            "The signatures of the dictionary of leaf {} are malformed.",
            lr.col
        )));
    }
    lr.sig_at = at + DICT_TSIG_HEAD;
    lr.sig_lg = hdr[1];
    Ok(())
}

unsafe fn look_from_head(
    seg: *mut SiftColSegmentC,
    col: c_int,
    bc: *mut SiftCBisectC,
) -> *mut DictLookC {
    // SAFETY: allocates and populates `DictLookC` from cached `DictLookHeadC`.
    unsafe {
        let l = seg_look_alloc(&mut *(seg));
        let lr = &mut *l;
        let h = &(*bc).head;
        lr.seg = seg;
        lr.col = col;
        lr.n = h.n;
        lr.fixed = h.fixed;
        lr.nbytes = h.nbytes;
        lr.boff_at = h.boff_at;
        lr.blk_at = h.blk_at;
        lr.blk_len = h.blk_len;
        lr.perm_at = h.perm_at;
        lr.perm_bits = h.perm_bits;
        lr.cum_at = h.cum_at;
        lr.hash_at = h.hash_at;
        lr.blocked = true;
        lr.blkno = u32::MAX;
        lr.sig_at = h.sig_at;
        lr.sig_lg = h.sig_lg;
        sift_r3_set_dict_look(l, 0);
        lr.stub.n = lr.n;
        lr.stub.look = &lr.look;
        lr.searchable = true;
        lr.bc = bc.cast();
        l
    }
}

unsafe fn look_at(
    seg: *mut SiftColSegmentC,
    col: c_int,
    off: u64,
    len: u64,
    bisect: bool,
) -> Result<*mut DictLookC, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if len < DICT_HEAD as u64 {
            return Err(seg_corrupt(format!(
                "The dictionary of leaf {col} is malformed."
            )));
        }
        let mut head = [0u32; 4];
        seg_read_impl(seg, off, DICT_HEAD, head.as_mut_ptr().cast())?;
        let hashed = (head[0] & DICT_HASHED) != 0;
        let packed = (head[0] & DICT_PERM_PACKED) != 0;
        head[0] &= !DICT_FLAGS;
        if head[0] != DICT_LOOKUP
            && head[0] != DICT_LOOKUP_COUNT
            && head[0] != DICT_BLOCKS
            && head[0] != DICT_PLAIN
        {
            return Ok(ptr::null_mut());
        }
        let l = seg_look_alloc(&mut *(seg));
        let lr = &mut *l;
        lr.seg = seg;
        lr.col = col;
        lr.n = head[1];
        if head[0] == DICT_PLAIN {
            if len - (DICT_HEAD as u64) < (u64::from(lr.n) + 1) * 4 {
                return Err(seg_corrupt(format!(
                    "The dictionary of leaf {col} is malformed."
                )));
            }
            lr.offs_at = off + DICT_HEAD as u64;

            seg_read_impl(
                seg,
                lr.offs_at + u64::from(lr.n) * 4,
                4,
                (&raw mut lr.nbytes).cast(),
            )?;
            lr.bytes_at = lr.offs_at + (u64::from(lr.n) + 1) * 4;
            if len - DICT_HEAD as u64 - (u64::from(lr.n) + 1) * 4 < u64::from(lr.nbytes) {
                return Err(seg_corrupt(format!(
                    "The dictionary of leaf {col} is malformed."
                )));
            }
        } else {
            if len < DICT_HEAD_LOOKUP as u64 {
                return Err(seg_corrupt(format!(
                    "The dictionary of leaf {col} is malformed."
                )));
            }
            seg_read_impl(seg, off, DICT_HEAD_LOOKUP, head.as_mut_ptr().cast())?;
            head[0] &= !DICT_FLAGS;
            lr.fixed = head[2];
            lr.nbytes = head[3];
            lr.blocked = true;
            lr.blkno = u32::MAX;
            let nblk = u64::from(lr.n).div_ceil(DICT_BLOCK as u64);
            lr.boff_at = off + DICT_HEAD_LOOKUP as u64;
            lr.blk_at = lr.boff_at + (nblk + 1) * 4;
            if lr.n == 0
                || (lr.fixed as usize) > SIFT_COL_DICT_MAX_ENTRY as usize
                || (lr.fixed != 0 && u64::from(lr.n) * u64::from(lr.fixed) != u64::from(lr.nbytes))
                || lr.blk_at > off + len
            {
                return Err(seg_corrupt(format!(
                    "The dictionary of leaf {col} is malformed."
                )));
            }
            let mut blen = 0u32;
            seg_read_impl(seg, lr.boff_at + nblk * 4, 4, (&raw mut blen).cast())?;
            lr.blk_len = u64::from(blen);
            let mut end = lr.blk_at + lr.blk_len;
            if head[0] == DICT_LOOKUP || head[0] == DICT_LOOKUP_COUNT {
                lr.perm_at = (lr.blk_at + lr.blk_len).div_ceil(4) * 4;
                lr.perm_bits = if packed { cdict_perm_bits(lr.n) } else { 0 };
                let perm_len = cdict_perm_bytes(lr.n, lr.perm_bits);
                if lr.perm_at + perm_len > off + len {
                    return Err(seg_corrupt(format!(
                        "The dictionary of leaf {col} is malformed."
                    )));
                }
                end = lr.perm_at + perm_len;
                let mut count_last = 0u32;
                if head[0] == DICT_LOOKUP_COUNT {
                    lr.cum_at = lr.perm_at + perm_len;
                    let chead = dict_count_head(lr.n);
                    if lr.cum_at + chead > off + len {
                        return Err(seg_corrupt(format!(
                            "The dictionary of leaf {col} is malformed."
                        )));
                    }

                    seg_read_impl(
                        seg,
                        lr.cum_at + 8 * u64::from(dict_count_nb(lr.n)) + 4,
                        4,
                        (&raw mut count_last).cast(),
                    )?;
                    if lr.cum_at + chead + u64::from(count_last) > off + len {
                        return Err(seg_corrupt(format!(
                            "The dictionary of leaf {col} is malformed."
                        )));
                    }
                    end = lr.cum_at + chead + u64::from(count_last);
                }
                let hash_at = if head[0] == DICT_LOOKUP_COUNT {
                    lr.cum_at + dict_count_head(lr.n) + u64::from(count_last)
                } else {
                    lr.perm_at + perm_len
                };
                validate_dict_hash_and_sig(l, lr, hashed, hash_at, off, len, end, col, 0)?;
                lr.searchable = true;
                if bisect && lr.n >= BISECT_MIN && head_cached() {
                    let bc: *mut SiftCBisectC = sift_cseg_bisect(seg.cast(), col).cast();
                    if !bc.is_null() {
                        (*bc).head = DictLookHeadC {
                            n: lr.n,
                            fixed: lr.fixed,
                            nbytes: lr.nbytes,
                            _pad0: 0,
                            offs_at: lr.offs_at,
                            bytes_at: lr.bytes_at,
                            boff_at: lr.boff_at,
                            blk_at: lr.blk_at,
                            blk_len: lr.blk_len,
                            perm_at: lr.perm_at,
                            perm_bits: lr.perm_bits,
                            _pad1: 0,
                            cum_at: lr.cum_at,
                            hash_at: lr.hash_at,
                            sig_at: lr.sig_at,
                            sig_lg: lr.sig_lg,
                            _pad2: 0,
                        };
                        (*bc).have_head = true;

                        lr.bc = bc.cast();
                    }
                }
            } else if lr.blk_at + lr.blk_len > off + len {
                return Err(seg_corrupt(format!(
                    "The dictionary of leaf {col} is malformed."
                )));
            } else {
                let hash_at = (lr.blk_at + lr.blk_len).div_ceil(4) * 4;
                validate_dict_hash_and_sig(
                    l,
                    lr,
                    hashed,
                    hash_at,
                    off,
                    len,
                    end,
                    col,
                    if hashed { 1 } else { 2 },
                )?;
            }
        }
        if !lr.blocked {
            // kind 3: plain (`NULL`, `NULL`, `str`)
            sift_r3_set_dict_look(l, 3);
            lr.stub.n = lr.n;
            lr.stub.look = &lr.look;
        }
        Ok(l)
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_dict_hash_and_sig(
    l: *mut DictLookC,
    lr: &mut DictLookC,
    hashed: bool,
    hash_at: u64,
    off: u64,
    len: u64,
    mut end: u64,
    col: c_int,
    look_kind: c_int,
) -> Result<(), SiftError> {
    if hashed {
        lr.hash_at = hash_at;
        let hbytes = u64::from(cdict_hash_slots(lr.n)) * 4;
        if lr.hash_at + hbytes > off + len {
            return Err(seg_corrupt(format!(
                "The dictionary of leaf {col} is malformed."
            )));
        }
        end = lr.hash_at + hbytes;
    }
    // SAFETY: checks trailing trigram signatures and installs lookup callbacks.
    unsafe {
        look_sig(l, off, len, end)?;
        sift_r3_set_dict_look(l, look_kind);
    }
    lr.stub.n = lr.n;
    lr.stub.look = &lr.look;
    Ok(())
}

pub(crate) unsafe fn seg_dict_look_impl(
    seg: *mut SiftColSegmentC,
    col: c_int,
) -> Result<*mut DictLookC, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let pv = &mut *(*seg).priv_ptr;
        let c = col as usize;
        if *pv.look_checked.add(c) {
            return Ok(*pv.look.add(c));
        }
        *pv.look_checked.add(c) = true;
        if head_cached() {
            let bc: *mut SiftCBisectC = sift_cseg_bisect_find(seg.cast(), col).cast();
            if !bc.is_null() && (*bc).have_head {
                let l = look_from_head(seg, col, bc);
                *pv.look.add(c) = l;
                return Ok(l);
            }
        }
        let (off, len) = seg_dict_region(seg, col)?;
        let sec_off = seg_sec_ref(&*seg, SIFT_SEC_DICT).off;
        let l = look_at(seg, col, sec_off + off, len, true)?;
        *pv.look.add(c) = l;
        Ok(l)
    }
}

#[inline]
pub(crate) fn look_lazy_left(l: &DictLookC) -> bool {
    l.blocked && u64::from(l.loads) * DICT_LAZY_LOADS < u64::from(l.n).div_ceil(DICT_BLOCK as u64)
}
