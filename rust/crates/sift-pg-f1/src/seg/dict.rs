//! Reads and caches string dictionaries of a Format 1 segment.
use crate::abi::bm::{DICTS_MAGIC, SIFT_COL_MAX_COLS, SIFT_SEC_DICT};
pub(crate) use crate::consts::{DICT_BLOCKS, DICT_LOOKUP, DICT_LOOKUP_COUNT};
use crate::host::{sift_cseg_bisect, sift_cseg_bisect_find};
pub(crate) use crate::leaf::segment_callbacks::sift_r3_set_lazy_view;
use crate::leaf::segment_callbacks::{sift_r3_dict_cached, sift_r3_set_dict_look};
use crate::pg::mcxt::host_mcxt_delete;
use crate::seg::points_read::point_leaves;
use crate::seg::segment::Segment;
use crate::seg::vers_live::{dict_ref_load, look_block};
use crate::seg::{
    DICT_BLOCK, DictLookC, DictLookHeadC, SIFT_COL_DICT_MAX_ENTRY, SegLeaf, SiftCBisectC, ckeyed_get, head_cached,
    seg_corrupt,
};
use crate::table::col::dict::{SiftCDictC, sift_cdict_plain_begin, sift_cdict_plain_bytes, sift_cdict_plain_valid};
use crate::table::col::dict_parse::sift_rs_cdict_parse;
pub(crate) use crate::table::col::dict_ser::DICT_PLAIN;
use crate::table::host_helpers::host_alloc;
use core::ffi::{c_char, c_int};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::McxtRef;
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
    if n <= 1 { 1 } else { 32 - (n - 1).leading_zeros() }
}
#[inline]
pub(crate) fn cdict_perm_bytes(n: u32, bits: u32) -> u64 {
    if bits == 0 { u64::from(n) * 4 } else { (u64::from(n) * u64::from(bits)).div_ceil(8).div_ceil(4) * 4 }
}
#[inline]
pub(crate) fn cdict_hash_slots(n: u32) -> u32 {
    n + n / 4 + 8
}
#[inline]
pub(crate) fn cdict_hash_cb(n: u32) -> u32 {
    (64 - u64::from(n).leading_zeros()).max(1)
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
#[cfg(feature = "testing")]
pub(crate) use crate::host::sift_stream_dict_count;
pub(crate) fn dict_region(seg: Segment<'_>, col: c_int) -> Result<(u64, u64), SiftError> {
    let _ = point_leaves(seg)?;
    let (sec, ncols) = (seg.section(SIFT_SEC_DICT), seg.columns().len());
    let mut next = seg.state().dict_end.get();
    let hdr: [u32; 2] = seg.read_one(sec.off)?;
    if hdr[0] != DICTS_MAGIC || hdr[1] != (ncols as u32) {
        return Err(seg_corrupt(format!("DICTS section starts with 0x{:08x}, {} leaves.", hdr[0], hdr[1])));
    }
    let mut tab = [0u64; SIFT_COL_MAX_COLS];
    seg.read(sec.off + 8, &mut tab[..ncols])?;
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
pub(crate) fn dict_load(seg: Segment<'_>, col: c_int, mcxt: McxtRef<'_>) -> Result<*mut SiftCDictC, SiftError> {
    let (off, len) = dict_region(seg, col)?;
    let at = seg.section(SIFT_SEC_DICT).off + off;
    if len >= DICT_HEAD as u64 {
        let head: [u32; 2] = seg.read_one(at)?;
        if head[0] == DICT_REF {
            return dict_ref_load(seg, col, at, len, mcxt);
        }
        if head[0] == DICT_PLAIN && (len - DICT_HEAD as u64) / 4 > u64::from(head[1]) {
            // SAFETY: `mcxt` is a live memory context; `d` is freshly allocated with `head[1] + 1` offsets.
            let d = unsafe { sift_cdict_plain_begin(mcxt.as_ptr(), head[1]) };
            let n_offs = head[1] as usize + 1;
            let off_bytes = (n_offs * 4) as u64;
            // SAFETY: `d.off` holds `n_offs` `u32` slots.
            seg.read(at + DICT_HEAD as u64, unsafe { opt_slice_mut((&*d).off, n_offs) })?;
            // SAFETY: `d` is freshly allocated in `mcxt`.
            if !unsafe { sift_cdict_plain_bytes(d, mcxt.as_ptr(), len - DICT_HEAD as u64 - off_bytes) } {
                return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
            }
            // SAFETY: `d.bytes` holds `d.nbytes` bytes.
            seg.read(at + DICT_HEAD as u64 + off_bytes, unsafe { opt_slice_mut((&*d).bytes, (&*d).nbytes) })?;
            // SAFETY: `d` is initialized.
            if !unsafe { sift_cdict_plain_valid(d) } {
                return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
            }
            return Ok(d);
        }
    }
    let mut data = vec![0u8; len as usize];
    seg.read(at, &mut data)?;
    let mut used = 0usize;
    let mut eb = SiftErrBuf::default();
    // SAFETY: `mcxt` is live and `data` has `len` bytes.
    let d = unsafe { sift_rs_cdict_parse(mcxt.as_ptr(), data.as_ptr().cast(), data.len(), &mut used, &mut eb) };
    if d.is_null() {
        return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
    }
    Ok(d)
}
pub(crate) fn cseg_dict(seg: Segment<'_>, col: c_int) -> Result<*mut SiftCDictC, SiftError> {
    if !seg.is_str(col) {
        return Ok(ptr::null_mut());
    }
    if seg.leaf(col).dict.is_null() {
        // SAFETY: `seg` is an open segment.
        let dict = unsafe { sift_r3_dict_cached(seg.as_ptr(), col)? };
        seg.change_leaf(col, |leaf| leaf.dict = dict);
    }
    Ok(seg.leaf(col).dict)
}
pub(crate) fn cseg_dict_release(seg: Segment<'_>) -> Result<(), SiftError> {
    for slot in seg.state().leaves.get() {
        let leaf = slot.get();
        if !leaf.stream_cx.is_null() {
            // SAFETY: `leaf.stream_cx` was created by `dict_stream` for this segment.
            unsafe { host_mcxt_delete(leaf.stream_cx)? };
            slot.set(SegLeaf { stream_cx: ptr::null_mut(), dict: ptr::null_mut(), ..leaf });
            #[cfg(feature = "testing")]
            sift_stream_dict_count(-1);
        }
    }
    Ok(())
}
pub(crate) unsafe fn look_code_str_impl(
    l: *mut DictLookC,
    code: u32,
    len_out: *mut u32,
    buf: *mut c_char,
) -> Result<*const c_char, SiftError> {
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
                look_block(lr, blk)?;
            }
            let s0 = usize::from(lr.blkoff[i]);
            let slen = usize::from(lr.blkoff[i + 1] - lr.blkoff[i]);
            *len_out = slen as u32;
            sift_pg_base::guard::copy_opt(lr.blkraw.as_ptr().add(s0), buf.cast::<u8>(), slen);
            return Ok(buf);
        }
        let seg = Segment::from_raw(lr.seg);
        let (slen, at) = if lr.fixed != 0 {
            (lr.fixed, lr.bytes_at + u64::from(code) * u64::from(lr.fixed))
        } else {
            let o: [u32; 2] = seg.read_one(lr.offs_at + u64::from(code) * 4)?;
            if o[1] < o[0] || o[1] > lr.nbytes || ((o[1] - o[0]) as usize) > SIFT_COL_DICT_MAX_ENTRY as usize {
                return Err(seg_corrupt(format!("The dictionary of leaf {} is malformed.", lr.col)));
            }
            (o[1] - o[0], lr.bytes_at + u64::from(o[0]))
        };
        *len_out = slen;
        seg.read(at, opt_slice_mut(buf.cast::<u8>(), slen as usize))?;
        Ok(buf)
    }
}
pub(crate) unsafe fn dict_perm_read(lr: &DictLookC, from: u32, codes: &mut [u32]) -> Result<(), SiftError> {
    // SAFETY: caller passes a `DictLookC` whose `seg` is an open segment.
    let seg = unsafe { Segment::from_raw(lr.seg) };
    if lr.perm_bits == 0 {
        return seg.read(lr.perm_at + u64::from(from) * 4, codes);
    }
    let bit = u64::from(from) * u64::from(lr.perm_bits);
    let nb = ((bit & 7) + (codes.len() as u64) * u64::from(lr.perm_bits)).div_ceil(8) as usize;
    let mut buf = vec![0u8; nb];
    seg.read(lr.perm_at + (bit >> 3), &mut buf)?;
    let sh0 = (bit & 7) as usize;
    let bits = lr.perm_bits;
    for (i, slot) in codes.iter_mut().enumerate() {
        *slot = ckeyed_get(&buf, sh0 + i * (bits as usize), bits);
    }
    Ok(())
}
fn seg_look_alloc(seg: Segment<'_>) -> *mut DictLookC {
    // SAFETY: `seg.mcxt` is live; zeroes the header fields up to `blkoff`.
    unsafe {
        let l: *mut DictLookC = host_alloc(seg.mcxt, size_of::<DictLookC>(), 128, false).cast();
        sift_pg_base::zero::zero_slice(l.cast::<u8>(), offset_of!(DictLookC, blkoff));
        l
    }
}
fn look_sig(seg: Segment<'_>, lr: &mut DictLookC, off: u64, len: u64, end: u64) -> Result<(), SiftError> {
    let at = off + (end - off).div_ceil(8) * 8;
    if at + DICT_TSIG_HEAD > off + len {
        return Ok(());
    }
    let hdr: [u32; 2] = seg.read_one(at)?;
    if hdr[0] != DICT_TSIG_MAGIC {
        return Ok(());
    }
    let nblk = u64::from(lr.n).div_ceil(DICT_BLOCK as u64);
    if hdr[1] < DICT_TSIG_LO_LG
        || hdr[1] > DICT_TSIG_HI_LG
        || at + DICT_TSIG_HEAD + nblk * u64::from((1u32 << hdr[1]) / 8) > off + len
    {
        return Err(seg_corrupt(format!("The signatures of the dictionary of leaf {} are malformed.", lr.col)));
    }
    lr.sig_at = at + DICT_TSIG_HEAD;
    lr.sig_lg = hdr[1];
    Ok(())
}
unsafe fn look_from_head(seg: Segment<'_>, col: c_int, bc: *mut SiftCBisectC) -> *mut DictLookC {
    unsafe {
        let l = seg_look_alloc(seg);
        let lr = &mut *l;
        let h = &(&*bc).head;
        lr.seg = seg.as_ptr();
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
fn look_at(seg: Segment<'_>, col: c_int, off: u64, len: u64, bisect: bool) -> Result<*mut DictLookC, SiftError> {
    if len < DICT_HEAD as u64 {
        return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
    }
    let mut head: [u32; 4] = [0; 4];
    seg.read(off, &mut head[..DICT_HEAD / 4])?;
    let hashed = (head[0] & DICT_HASHED) != 0;
    let packed = (head[0] & DICT_PERM_PACKED) != 0;
    head[0] &= !DICT_FLAGS;
    if head[0] != DICT_LOOKUP && head[0] != DICT_LOOKUP_COUNT && head[0] != DICT_BLOCKS && head[0] != DICT_PLAIN {
        return Ok(ptr::null_mut());
    }
    let l = seg_look_alloc(seg);
    // SAFETY: `l` is freshly allocated in `seg.mcxt` and uniquely owned during initialization.
    let lr = unsafe { &mut *l };
    lr.seg = seg.as_ptr();
    lr.col = col;
    lr.n = head[1];
    if head[0] == DICT_PLAIN {
        if len - (DICT_HEAD as u64) < (u64::from(lr.n) + 1) * 4 {
            return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
        }
        lr.offs_at = off + DICT_HEAD as u64;
        lr.nbytes = seg.read_one(lr.offs_at + u64::from(lr.n) * 4)?;
        lr.bytes_at = lr.offs_at + (u64::from(lr.n) + 1) * 4;
        if len - DICT_HEAD as u64 - (u64::from(lr.n) + 1) * 4 < u64::from(lr.nbytes) {
            return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
        }
    } else {
        if len < DICT_HEAD_LOOKUP as u64 {
            return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
        }
        seg.read(off, &mut head[..DICT_HEAD_LOOKUP / 4])?;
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
            return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
        }
        let blen: u32 = seg.read_one(lr.boff_at + nblk * 4)?;
        lr.blk_len = u64::from(blen);
        let mut end = lr.blk_at + lr.blk_len;
        if head[0] == DICT_LOOKUP || head[0] == DICT_LOOKUP_COUNT {
            lr.perm_at = (lr.blk_at + lr.blk_len).div_ceil(4) * 4;
            lr.perm_bits = if packed { cdict_perm_bits(lr.n) } else { 0 };
            let perm_len = cdict_perm_bytes(lr.n, lr.perm_bits);
            if lr.perm_at + perm_len > off + len {
                return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
            }
            end = lr.perm_at + perm_len;
            let mut count_last = 0u32;
            if head[0] == DICT_LOOKUP_COUNT {
                lr.cum_at = lr.perm_at + perm_len;
                let chead = dict_count_head(lr.n);
                if lr.cum_at + chead > off + len {
                    return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
                }
                count_last = seg.read_one(lr.cum_at + 8 * u64::from(dict_count_nb(lr.n)) + 4)?;
                if lr.cum_at + chead + u64::from(count_last) > off + len {
                    return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
                }
                end = lr.cum_at + chead + u64::from(count_last);
            }
            let hash_at = if head[0] == DICT_LOOKUP_COUNT {
                lr.cum_at + dict_count_head(lr.n) + u64::from(count_last)
            } else {
                lr.perm_at + perm_len
            };
            validate_dict_hash_and_sig(seg, lr, hashed, hash_at, off, len, end, col, 0)?;
            lr.searchable = true;
            if bisect && lr.n >= BISECT_MIN && head_cached() {
                // SAFETY: `seg` is an open segment; `sift_cseg_bisect` returns null or a cache entry.
                let bc: *mut SiftCBisectC = unsafe { sift_cseg_bisect(seg.as_ptr().cast(), col).cast() };
                if let Some(bcr) = unsafe { bc.as_mut() } {
                    bcr.head = DictLookHeadC {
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
                    bcr.have_head = true;
                    lr.bc = bc.cast();
                }
            }
        } else if lr.blk_at + lr.blk_len > off + len {
            return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
        } else {
            let hash_at = (lr.blk_at + lr.blk_len).div_ceil(4) * 4;
            validate_dict_hash_and_sig(seg, lr, hashed, hash_at, off, len, end, col, if hashed { 1 } else { 2 })?;
        }
    }
    if !lr.blocked {
        // SAFETY: `lr` is initialized and lives in `seg.mcxt`.
        unsafe { sift_r3_set_dict_look(ptr::from_mut(lr), 3) };
        lr.stub.n = lr.n;
        lr.stub.look = &lr.look;
    }
    Ok(l)
}
#[allow(clippy::too_many_arguments)]
fn validate_dict_hash_and_sig(
    seg: Segment<'_>,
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
            return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
        }
        end = lr.hash_at + hbytes;
    }
    look_sig(seg, lr, off, len, end)?;
    // SAFETY: `lr` is initialized and lives in `seg.mcxt`.
    unsafe { sift_r3_set_dict_look(ptr::from_mut(lr), look_kind) };
    lr.stub.n = lr.n;
    lr.stub.look = &lr.look;
    Ok(())
}
pub(crate) fn dict_look(seg: Segment<'_>, col: c_int) -> Result<*mut DictLookC, SiftError> {
    let leaf = seg.leaf(col);
    if leaf.look_checked {
        return Ok(leaf.look);
    }
    seg.change_leaf(col, |leaf| leaf.look_checked = true);
    if head_cached() {
        // SAFETY: `seg` is an open segment; `sift_cseg_bisect_find` returns null or a cache entry.
        let bc: *mut SiftCBisectC = unsafe { sift_cseg_bisect_find(seg.as_ptr().cast(), col).cast() };
        if unsafe { bc.as_ref() }.is_some_and(|b| b.have_head) {
            // SAFETY: `bc` is non-null and initialized.
            let l = unsafe { look_from_head(seg, col, bc) };
            seg.change_leaf(col, |leaf| leaf.look = l);
            return Ok(l);
        }
    }
    let (off, len) = dict_region(seg, col)?;
    let sec_off = seg.section(SIFT_SEC_DICT).off;
    let l = look_at(seg, col, sec_off + off, len, true)?;
    seg.change_leaf(col, |leaf| leaf.look = l);
    Ok(l)
}
#[inline]
pub(crate) fn look_lazy_left(l: &DictLookC) -> bool {
    l.blocked && u64::from(l.loads) * DICT_LAZY_LOADS < u64::from(l.n).div_ceil(DICT_BLOCK as u64)
}
