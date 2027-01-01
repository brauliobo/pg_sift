//! Reads and caches string dictionaries of a Format 1 segment.
use crate::abi::bm::{DICTS_MAGIC, SIFT_SEC_DICT};
pub(crate) use crate::consts::{DICT_BLOCKS, DICT_LOOKUP, DICT_LOOKUP_COUNT};
use crate::host::{sift_cseg_bisect, sift_cseg_bisect_find};
use crate::pg::mcxt::host_mcxt_delete;
use crate::seg::points_read::point_leaves;
use crate::seg::segment::Segment;
use crate::seg::vers_live::{dict_ref_load, look_block};
use crate::seg::{
    DICT_BLOCK, DictLookC, DictLookHeadC, SIFT_COL_DICT_MAX_ENTRY, SiftCBisectC, ckeyed_get, head_cached, seg_corrupt,
};
use crate::table::col::dict::{SiftCDictC, sift_cdict_plain_begin, sift_cdict_plain_bytes, sift_cdict_plain_valid};
use crate::table::col::dict_parse::sift_rs_cdict_parse;
pub(crate) use crate::table::col::dict_ser::DICT_PLAIN;
use core::cell::{Cell, RefCell, RefMut};
use core::ffi::c_int;
use core::mem::ManuallyDrop;
use core::mem::size_of;
use sift_abi::SiftErrBuf;
use sift_f1_store::dict::Dictionary;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{McxtRef, palloc_aligned_in_checked};
use sift_pg_col::host::types::DictLookup;
pub(crate) unsafe fn parsed_dictionary(d: &SiftCDictC) -> Dictionary<'_> {
    let d = unsafe { crate::table::views::CDictView::from_ref(d) };
    Dictionary { offsets: d.off, bytes: d.bytes }
}
pub(crate) unsafe fn column_dictionary(d: &crate::table::col::dict::SiftColDictC) -> Dictionary<'_> {
    let offsets = unsafe { opt_slice(d.off, d.n as usize + 1) };
    let bytes = unsafe { opt_slice(d.bytes.cast(), offsets.last().copied().unwrap_or(0) as usize) };
    Dictionary { offsets, bytes }
}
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
    let tab = super::zone_prune::read_leaf_offset_table(seg, sec.off, ncols, DICTS_MAGIC, "DICTS")?;
    let off = tab[col as usize];
    let next = tab[..ncols].iter().copied().filter(|&t| t > off).fold(seg.state().dict_end.get(), u64::min);
    if off == 0 || off >= sec.len {
        return Err(seg_corrupt(format!("Leaf {col} has no dictionary.")));
    }
    Ok((off, next - off))
}
pub(super) fn plain_dict<F>(
    memory: McxtRef<'_>,
    col: c_int,
    n: u32,
    offsets: impl FnOnce(&mut [u32]) -> Result<(u64, F), SiftError>,
) -> Result<&mut SiftCDictC, SiftError>
where
    F: FnOnce(&mut [u8]) -> Result<(), SiftError>,
{
    // SAFETY: the constructor allocates the header and offset table separately in memory.
    unsafe {
        let d = sift_cdict_plain_begin(memory, n).ok_or_else(|| SiftError::oom("out of memory", String::new()))?;

        let (room, fill) = offsets(opt_slice_mut(d.off, n as usize + 1))?;
        if !sift_cdict_plain_bytes(d, room) || !sift_cdict_plain_valid(d) {
            return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
        }
        sift_pg_base::zero::zero_slice(d.bytes, d.nbytes);
        fill(opt_slice_mut(d.bytes, d.nbytes))?;
        Ok(d)
    }
}
pub(crate) fn dict_load<'cx>(
    seg: Segment<'_>,
    col: c_int,
    mcxt: McxtRef<'cx>,
) -> Result<&'cx mut SiftCDictC, SiftError> {
    let (off, len) = dict_region(seg, col)?;
    let at = seg.section(SIFT_SEC_DICT).off + off;
    if len >= DICT_HEAD as u64 {
        let head: [u32; 2] = seg.read_one(at)?;
        if head[0] == DICT_REF {
            return dict_ref_load(seg, col, at, len, mcxt);
        }
        if head[0] == DICT_PLAIN && (len - DICT_HEAD as u64) / 4 > u64::from(head[1]) {
            return plain_dict(mcxt, col, head[1], |offsets| {
                let start = at + DICT_HEAD as u64;
                seg.read(start, offsets)?;
                let bytes = start + size_of_val(offsets) as u64;
                Ok((at + len - bytes, move |data: &mut [u8]| seg.read(bytes, data)))
            });
        }
    }
    let mut data = vec![0u8; len as usize];
    seg.read(at, &mut data)?;
    let mut used = 0usize;
    let mut eb = SiftErrBuf::default();
    // SAFETY: `mcxt` is live and `data` has `len` bytes.
    let d = unsafe { sift_rs_cdict_parse(mcxt.as_ptr(), data.as_ptr().cast(), data.len(), &mut used, &mut eb) };
    // SAFETY: the parser returns a fresh dictionary in mcxt or null.
    unsafe { d.as_mut() }.ok_or_else(|| seg_corrupt(format!("The dictionary of leaf {col} is malformed.")))
}
pub(super) fn loaded_dict<'s>(seg: Segment<'s>, col: c_int) -> Result<Option<&'s Cell<SiftCDictC>>, SiftError> {
    let leaf = seg.leaf(col);
    if leaf.dict.is_some() {
        return Ok(leaf.dict);
    }
    let Some(stream) = leaf.stream else { return Ok(None) };
    let memory = stream.memory.try_borrow().map_err(|_| SiftError::invariant("stream dictionary is being replaced"))?;
    Ok(memory.is_some().then_some(&stream.dict))
}
pub(crate) fn cseg_dict<'s>(seg: Segment<'s>, col: c_int) -> Result<Option<&'s Cell<SiftCDictC>>, SiftError> {
    if !seg.is_str(col) {
        return Ok(None);
    }
    if let Some(dict) = loaded_dict(seg, col)? {
        return Ok(Some(dict));
    }
    // SAFETY: the backend pins the dictionary until segment close. Searches may update its indexes.
    let dict = unsafe {
        crate::leaf::pg::cseg_dict_cached(core::ptr::from_ref(seg.record()).cast_mut().cast(), i64::from(col))?
            .cast::<Cell<SiftCDictC>>()
            .as_ref()
    };
    seg.change_leaf(col, |leaf| leaf.dict = dict);
    Ok(dict)
}
pub(crate) fn cseg_dict_release(seg: Segment<'_>) -> Result<(), SiftError> {
    for leaf in seg.state().leaves.get() {
        let Some(memory) = leaf.get().stream.and_then(|s| s.memory.take()) else { continue };
        // SAFETY: the stream has been removed, and no decoder still holds its dictionary.
        unsafe { host_mcxt_delete(ManuallyDrop::into_inner(memory).into_raw())? };
        #[cfg(feature = "testing")]
        sift_stream_dict_count(-1);
    }
    Ok(())
}
pub(crate) fn look_bytes<'a>(lr: &'a mut DictLookC<'_>, code: u32) -> Result<&'a [u8], SiftError> {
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
        let entry = &lr.blkraw[s0..usize::from(lr.blkoff[i + 1])];
        let bytes = &mut lr.buf[..entry.len()];
        bytes.copy_from_slice(entry);
        return Ok(bytes);
    }
    let seg = Segment::for_lookup(lr);
    let (slen, at) = if lr.fixed != 0 {
        (lr.fixed, lr.bytes_at + u64::from(code) * u64::from(lr.fixed))
    } else {
        let o: [u32; 2] = seg.read_one(lr.offs_at + u64::from(code) * 4)?;
        if o[1] < o[0] || o[1] > lr.nbytes || ((o[1] - o[0]) as usize) > SIFT_COL_DICT_MAX_ENTRY as usize {
            return Err(seg_corrupt(format!("The dictionary of leaf {} is malformed.", lr.col)));
        }
        (o[1] - o[0], lr.bytes_at + u64::from(o[0]))
    };
    let bytes = &mut lr.buf[..slen as usize];
    seg.read(at, bytes)?;
    Ok(bytes)
}
pub(super) fn dict_perm_read(
    seg: Segment<'_>,
    lr: &DictLookC<'_>,
    from: u32,
    codes: &mut [u32],
) -> Result<(), SiftError> {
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
fn seg_look_alloc(seg: Segment<'_>, col: c_int, kind: c_int) -> Result<&DictLookup<'_>, SiftError> {
    let owner = palloc_aligned_in_checked(seg.mcxt, size_of::<DictLookup<'_>>(), 128, true)?.cast::<DictLookup<'_>>();
    // SAFETY: initialize the callback and borrow state before exposing the pinned record.
    unsafe {
        let look = owner.cast::<DictLookC<'_>>();
        (*look).seg = seg.record();
        crate::leaf::pg::look(look.cast(), i64::from(kind));
        (*look).col = col;
        (*look).stub.look = owner.cast();
        (&raw mut (*owner).access).write(RefCell::new(()));
        Ok(&*owner)
    }
}
pub(crate) fn borrow_lookup<'a, 's>(owner: &'a DictLookup<'s>) -> Result<RefMut<'a, DictLookC<'s>>, SiftError> {
    // SAFETY: each reader and callback takes the same exclusive borrow before accessing the record.
    let access = owner.access.try_borrow_mut().map_err(|_| SiftError::invariant("dictionary lookup already in use"))?;
    Ok(RefMut::map(access, |_| unsafe { &mut *owner.record.get() }))
}
fn look_sig(seg: Segment<'_>, lr: &mut DictLookC<'_>, off: u64, len: u64, end: u64) -> Result<(), SiftError> {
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
fn look_from_head<'s>(seg: Segment<'s>, col: c_int, bc: &'s SiftCBisectC) -> Result<&'s DictLookup<'s>, SiftError> {
    let owner = seg_look_alloc(seg, col, 0)?;
    let lr = &mut *borrow_lookup(owner)?;
    let h = bc.head.get();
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
    lr.stub.n = lr.n;
    lr.searchable = true;
    lr.bc = Some(bc);
    Ok(owner)
}
fn look_at(seg: Segment<'_>, col: c_int, off: u64, len: u64) -> Result<Option<&DictLookup<'_>>, SiftError> {
    if len < DICT_HEAD as u64 {
        return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
    }
    let mut head: [u32; 4] = [0; 4];
    seg.read(off, &mut head[..DICT_HEAD / 4])?;
    let hashed = (head[0] & DICT_HASHED) != 0;
    let packed = (head[0] & DICT_PERM_PACKED) != 0;
    head[0] &= !DICT_FLAGS;
    let kind = match head[0] {
        DICT_LOOKUP | DICT_LOOKUP_COUNT => 0,
        DICT_BLOCKS if hashed => 1,
        DICT_BLOCKS => 2,
        DICT_PLAIN => 3,
        _ => return Ok(None),
    };
    let owner = seg_look_alloc(seg, col, kind)?;
    let lr = &mut *borrow_lookup(owner)?;
    lr.n = head[1];
    lr.stub.n = lr.n;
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
            validate_dict_hash_and_sig(seg, lr, hashed, hash_at, off, len, end, col)?;
            lr.searchable = true;
            if lr.n >= BISECT_MIN && head_cached() {
                // SAFETY: `seg` is an open segment; `sift_cseg_bisect` returns null or a cache entry.
                lr.bc = unsafe { sift_cseg_bisect(seg.record(), col) };
                if let Some(bcr) = lr.bc {
                    bcr.head.set(DictLookHeadC {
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
                    });
                    bcr.have_head.set(true);
                }
            }
        } else if lr.blk_at + lr.blk_len > off + len {
            return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
        } else {
            let hash_at = (lr.blk_at + lr.blk_len).div_ceil(4) * 4;
            validate_dict_hash_and_sig(seg, lr, hashed, hash_at, off, len, end, col)?;
        }
    }
    Ok(Some(owner))
}
#[allow(clippy::too_many_arguments)]
fn validate_dict_hash_and_sig(
    seg: Segment<'_>,
    lr: &mut DictLookC<'_>,
    hashed: bool,
    hash_at: u64,
    off: u64,
    len: u64,
    mut end: u64,
    col: c_int,
) -> Result<(), SiftError> {
    if hashed {
        lr.hash_at = hash_at;
        let hbytes = u64::from(cdict_hash_slots(lr.n)) * 4;
        if lr.hash_at + hbytes > off + len {
            return Err(seg_corrupt(format!("The dictionary of leaf {col} is malformed.")));
        }
        end = lr.hash_at + hbytes;
    }
    look_sig(seg, lr, off, len, end)
}
fn read_lookup(seg: Segment<'_>, col: c_int) -> Result<Option<&DictLookup<'_>>, SiftError> {
    if head_cached() {
        // SAFETY: the cache pins the bisect entry for this segment on the backend thread.
        let cached = unsafe { sift_cseg_bisect_find(seg.record(), col) };
        if let Some(bc) = cached.filter(|bc| bc.have_head.get()) {
            return look_from_head(seg, col, bc).map(Some);
        }
    }
    let (off, len) = dict_region(seg, col)?;
    look_at(seg, col, seg.section(SIFT_SEC_DICT).off + off, len)
}
pub(super) fn lookup_entry(seg: Segment<'_>, col: c_int) -> Result<Option<&DictLookup<'_>>, SiftError> {
    if let Some(entry) = seg.leaf(col).look {
        return Ok(entry);
    }
    let entry = read_lookup(seg, col)?;
    seg.change_leaf(col, |leaf| leaf.look = Some(entry));
    Ok(entry)
}
pub(super) fn dict_look(seg: Segment<'_>, col: c_int) -> Result<Option<RefMut<'_, DictLookC<'_>>>, SiftError> {
    lookup_entry(seg, col)?.map(borrow_lookup).transpose()
}
#[inline]
pub(crate) fn look_lazy_left(l: &DictLookC<'_>) -> bool {
    l.blocked && u64::from(l.loads) * DICT_LAZY_LOADS < u64::from(l.n).div_ceil(DICT_BLOCK as u64)
}
