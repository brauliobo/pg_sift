//! Looks keys up in the point directory of a leaf.
use crate::abi::bm::{
    SIFT_CPOINT_DENSE, SIFT_CPOINT_EMPTY, SIFT_CPOINT_LIST, SIFT_CPOINT_SEG_ROWS, SIFT_CPOINT_TID_LIST,
    SIFT_CPOINT_TID_MAXOFF, sift_r3_mcxt_current,
};
use crate::seg::core::unit_of_sb;
use crate::seg::points_read::point_leaves;
use crate::seg::segment::Segment;
use crate::seg::{PointLeafC, SIFT_SB_SHIFT, seg_corrupt};
use crate::table::col::point::{SiftCPackParC, sift_cpoint_hash};
use crate::table::host_helpers::host_alloc;
use core::ffi::c_int;
use sift_abi::varint::get_varint_upto;
use sift_host::SiftError;
pub const SIFT_CPOINT_MAX_ROWS: u32 = 65_536;
pub use crate::scan::SIFT_CPOINT_CHUNK_MIN;
#[inline]
fn cpoint_pos(hash: u64, nslots: u32, exact: bool) -> u32 {
    if exact { (((hash >> 32) * u64::from(nslots)) >> 32) as u32 } else { ((hash >> 32) as u32) & (nslots - 1) }
}
#[inline]
fn cpoint_slot_is(slot: u64, hash: u64) -> bool {
    (slot >> 32) == (hash & 0xFFFF_FFFF)
}
#[inline]
fn cpoint_tid_slot_is(slot: u64, hash: u64) -> bool {
    (slot >> 48) == (hash & 0xFFFF)
}
#[inline]
fn cpoint_pk_locate(par: &SiftCPackParC, key: i64, hash: u64) -> Option<(u32, u64)> {
    let k = if par.dense != 0 {
        if key < par.kmin {
            return None;
        }
        let d = (key as u64).wrapping_sub(par.kmin as u64);
        if (d >> par.rbits) >= u64::from(par.nbuckets) {
            return None;
        }
        d
    } else {
        hash >> (64 - par.nbuckets.trailing_zeros() - u32::from(par.rbits))
    };
    let bucket = (k >> par.rbits) as u32;
    let rem = k & ((1u64 << par.rbits) - 1);
    Some((bucket, rem))
}
/// The `n` bits from bit `at` on, at most 57, in a buffer with eight bytes behind them.
#[inline]
pub(super) fn cpoint_pk_get(buf: &[u8], at: u64, n: u8) -> u64 {
    let byte = (at / 8) as usize;
    let w = u64::from_ne_bytes(buf[byte..].first_chunk().copied().unwrap_or([0; 8]));
    (w >> (at % 8)) & ((1u64 << n) - 1)
}
#[inline]
pub(super) fn tid_payload(slot: u64) -> u64 {
    slot & ((1u64 << 48) - 1)
}
#[inline]
pub(super) fn cpoint_tid_key(code: u64) -> u64 {
    ((code >> 9) << 16) | (code & (SIFT_CPOINT_TID_MAXOFF - 1))
}
#[inline]
pub(super) fn cpoint_pk_tid(par: &SiftCPackParC, code: u64) -> u64 {
    let pmul = u64::from(par.pmul);
    ((par.pbase + code / pmul) << 16) | (code % pmul)
}
/// The directory of leaf `col`.
pub(crate) fn point_leaf<'s>(seg: Segment<'s>, col: c_int) -> Result<Option<&'s PointLeafC>, SiftError> {
    Ok(point_leaves(seg)?.get(col as usize).filter(|leaf| leaf.nslots != 0))
}
/// The directory of leaf `col` when it lists heap addresses.
pub(super) fn address_leaf<'s>(seg: Segment<'s>, col: c_int) -> Result<Option<&'s PointLeafC>, SiftError> {
    Ok(point_leaf(seg, col)?.filter(|leaf| leaf.tids))
}
fn row_leaf<'s>(seg: Segment<'s>, col: c_int) -> Result<Option<&'s PointLeafC>, SiftError> {
    Ok(point_leaf(seg, col)?.filter(|leaf| !leaf.tids))
}
pub(crate) fn lists_addresses(seg: Segment<'_>, col: c_int) -> Result<bool, SiftError> {
    Ok(address_leaf(seg, col)?.is_some())
}
pub(crate) fn point_count(seg: Segment<'_>, col: c_int) -> Result<u32, SiftError> {
    Ok(point_leaf(seg, col)?.map_or(0, |leaf| leaf.count))
}
pub(crate) fn point_keys(seg: Segment<'_>, col: c_int) -> Result<u32, SiftError> {
    Ok(point_leaf(seg, col)?.map_or(0, |leaf| leaf.nkeys))
}
/// Where word `off` behind the slots of a directory lies in the stream.
pub(super) fn word_at(leaf: &PointLeafC, off: u32) -> u64 {
    leaf.at + u64::from(leaf.nslots) * 8 + u64::from(off) * 4
}
/// The count and the bytes of the coded list at word `off`.
pub(super) fn code_list_head(
    seg: Segment<'_>,
    col: c_int,
    leaf: &PointLeafC,
    off: u32,
) -> Result<(u32, u32), SiftError> {
    let words = leaf.words;
    if off >= words || words - off < 2 {
        return Err(seg_corrupt(format!("The point directory of leaf {col} has a list at word {off} of {words}.")));
    }
    let [count, bytes]: [u32; 2] = seg.read_one(word_at(leaf, off))?;
    if count < 2
        || count > leaf.count
        || bytes < count
        || bytes > 6 * count
        || u64::from(off) + 2 + u64::from(bytes.div_ceil(4)) > u64::from(words)
    {
        return Err(seg_corrupt(format!(
            "The point directory of leaf {col} has a list of {count} codes in {bytes} bytes at word {off} of {words}."
        )));
    }
    Ok((count, bytes))
}
/// The ascending codes up to `max` of the list at word `off` and the words that it takes, unless it has over `room`.
pub(super) fn read_codes(
    seg: Segment<'_>,
    col: c_int,
    leaf: &PointLeafC,
    off: u32,
    max: u64,
    room: u32,
) -> Result<Option<(Vec<u64>, u32)>, SiftError> {
    let (count, bytes) = code_list_head(seg, col, leaf, off)?;
    if count > room {
        return Ok(None);
    }
    let mut stored = vec![0u8; bytes.next_multiple_of(4) as usize];
    seg.read(word_at(leaf, off + 2), &mut stored)?;
    let (mut rest, padding) = stored.split_at(bytes as usize);
    if padding.iter().any(|&byte| byte != 0) {
        return Err(seg_corrupt(format!(
            "The point directory of leaf {col} has a list at word {off} whose padding is not zero."
        )));
    }
    let disorder = || {
        seg_corrupt(format!(
            "The point directory of leaf {col} has a list at word {off} that does not hold {count} ascending codes."
        ))
    };
    let mut codes = Vec::with_capacity(count as usize);
    let mut last = 0u64;
    for i in 0..count {
        let (step, used) = get_varint_upto(rest, u64::BITS).ok_or_else(disorder)?;
        if (i > 0 && step == 0) || step > max || last + step > max {
            return Err(disorder());
        }
        last += step;
        codes.push(last);
        rest = &rest[used..];
    }
    if !rest.is_empty() {
        return Err(seg_corrupt(format!(
            "The point directory of leaf {col} has a list at word {off} that is longer than its {count} codes."
        )));
    }
    Ok(Some((codes, 2 + bytes.div_ceil(4))))
}
/// The number of rows in the plain list at word `off`; they start one word later.
pub(super) fn row_list_len(seg: Segment<'_>, col: c_int, leaf: &PointLeafC, off: u32) -> Result<u32, SiftError> {
    let words = leaf.words;
    if off >= words {
        return Err(seg_corrupt(format!("The point directory of leaf {col} has a list at word {off} of {words}.")));
    }
    let count: u32 = seg.read_one(word_at(leaf, off))?;
    if count < 2 || count > leaf.count || u64::from(off) + 1 + u64::from(count) > u64::from(words) {
        return Err(seg_corrupt(format!(
            "The point directory of leaf {col} has a list of {count} rows at word {off} of {words}."
        )));
    }
    Ok(count)
}
fn point_probe_packed(
    seg: Segment<'_>,
    col: c_int,
    leaf: &PointLeafC,
    key: i64,
    hash: u64,
    mut found: impl FnMut(u64, u32) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let par = &leaf.pk;
    let Some((bucket, rem)) = cpoint_pk_locate(par, key, hash) else {
        return Ok(());
    };
    let [start, end]: [u32; 2] = seg.read_one(leaf.at + u64::from(bucket) * 4)?;
    if start > end || end > leaf.nslots {
        return Err(seg_corrupt(format!(
            "The packed point directory of leaf {col} has the bucket {bucket} from entry {start} to {end} of {}.",
            leaf.nslots
        )));
    }
    if start == end {
        return Ok(());
    }
    let width = u64::from(par.rbits) + u64::from(par.pbits);
    let dir = (u64::from(par.nbuckets + 1) * 4).next_multiple_of(8);
    let first = (u64::from(start) * width) / 8;
    let last = (u64::from(end) * width).div_ceil(8);
    let len = (last - first) as usize;
    let mut entries = vec![0u8; len + 8];
    seg.read(leaf.at + dir + first, &mut entries[..len])?;
    for entry in start..end {
        let at = u64::from(entry) * width - first * 8;
        if cpoint_pk_get(&entries, at, par.rbits) != rem {
            continue;
        }
        let code = cpoint_pk_get(&entries, at + u64::from(par.rbits), par.pbits);
        let slot = if leaf.tids {
            ((hash & 0xFFFF) << 48) | cpoint_pk_tid(par, code)
        } else {
            ((hash & 0xFFFF_FFFF) << 32) | code
        };
        found(slot, entry)?;
    }
    Ok(())
}
/// Calls `found` with each slot that may belong to `key` and its position.
pub(super) fn point_probe(
    seg: Segment<'_>,
    col: c_int,
    leaf: &PointLeafC,
    key: i64,
    mut found: impl FnMut(u64, u32) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let hash = sift_cpoint_hash(key);
    if leaf.packed {
        return point_probe_packed(seg, col, leaf, key, hash, found);
    }
    let mut pos = cpoint_pos(hash, leaf.nslots, leaf.exact);
    let mut window = [0u64; 8];
    for _ in 0..leaf.nslots / 8 + 2 {
        let slots = &mut window[..8.min((leaf.nslots - pos) as usize)];
        seg.read(leaf.at + u64::from(pos) * 8, slots)?;
        for &slot in slots.iter() {
            if slot == SIFT_CPOINT_EMPTY {
                return Ok(());
            }
            if if leaf.tids { cpoint_tid_slot_is(slot, hash) } else { cpoint_slot_is(slot, hash) } {
                found(slot, pos)?;
            }
            pos += 1;
        }
        if pos == leaf.nslots {
            pos = 0;
        }
    }
    Err(seg_corrupt(format!("The point directory of leaf {col} has no empty slot.")))
}
/// Collects the heap addresses that slots of a directory list.
pub(super) struct Addresses<'s, 'k> {
    seg: Segment<'s>,
    col: c_int,
    leaf: &'s PointLeafC,
    /// The units to take addresses of and the last of them.
    keep: Option<(&'k [u64], u32)>,
    limit: usize,
    pub(super) found: Vec<u64>,
    /// The slots hold more than `limit` addresses.
    over: bool,
    /// The words that the lists take.
    pub(super) words: u32,
    slots: u32,
    /// The superblock range of the last address and its unit.
    unit: Option<(u32, u32)>,
}
impl<'s, 'k> Addresses<'s, 'k> {
    pub(super) const fn new(seg: Segment<'s>, col: c_int, leaf: &'s PointLeafC) -> Self {
        Self {
            seg,
            col,
            leaf,
            keep: None,
            limit: usize::MAX,
            found: Vec::new(),
            over: false,
            words: 0,
            slots: 0,
            unit: None,
        }
    }
    fn unit_of(&mut self, key: u64) -> Result<u32, SiftError> {
        let sb = ((key >> 16) as u32) >> SIFT_SB_SHIFT;
        let unit = match self.unit {
            Some((last, unit)) if last == sb => unit,
            _ => unit_of_sb(self.seg, sb),
        };
        let off = key & 0xFFFF;
        if unit >= self.seg.nsb || off >= SIFT_CPOINT_TID_MAXOFF || off == 0 {
            return Err(seg_corrupt(format!(
                "The point directory of leaf {} lists the address {key:x}, which is in no unit of the segment.",
                self.col
            )));
        }
        self.unit = Some((sb, unit));
        Ok(unit)
    }
    /// Takes an address of a kept unit; false when no later one is.
    fn push(&mut self, key: u64) -> Result<bool, SiftError> {
        let unit = self.unit_of(key)?;
        if self.keep.is_none_or(|(keep, _)| bit_test(keep, unit)) {
            self.found.push(key);
        }
        Ok(self.keep.is_none_or(|(_, last)| unit <= last))
    }
    pub(super) fn add_slot(&mut self, slot: u64) -> Result<(), SiftError> {
        let payload = tid_payload(slot);
        self.slots += 1;
        if (payload & 0xFFFF) != SIFT_CPOINT_TID_LIST {
            self.over |= self.found.len() == self.limit;
            if !self.over {
                self.push(payload)?;
            }
            return Ok(());
        }
        let room = u32::try_from(self.limit - self.found.len()).unwrap_or(u32::MAX);
        let off = (payload >> 16) as u32;
        let Some((codes, words)) = read_codes(self.seg, self.col, self.leaf, off, (1u64 << 41) - 1, room)? else {
            self.over = true;
            return Ok(());
        };
        self.words += words;
        for code in codes {
            if !self.push(cpoint_tid_key(code))? {
                break;
            }
        }
        Ok(())
    }
    /// The addresses in order, each once.
    fn into_sorted(mut self) -> Vec<u64> {
        if self.slots > 1 {
            self.found.sort_unstable();
            self.found.dedup();
        }
        self.found
    }
}
#[inline]
fn bit_test(bits: &[u64], at: u32) -> bool {
    (bits[(at / 64) as usize] >> (at % 64)) & 1 != 0
}
/// The last of the first `n` bits that is set.
fn last_set(bits: &[u64], n: u32) -> Option<u32> {
    (0..n).rev().find(|&at| bit_test(bits, at))
}
/// The heap addresses of the rows with one of `keys` in the units of `keep`, unless there are over `limit`.
///
/// Slots that `seen` has are left out, and `seen` gets the slots of this lookup.
pub(super) fn find_addresses(
    seg: Segment<'_>,
    col: c_int,
    keys: &[i64],
    keep: Option<&[u64]>,
    limit: usize,
    mut seen: Option<&mut [u64]>,
) -> Result<Option<Vec<u64>>, SiftError> {
    let Some(leaf) = address_leaf(seg, col)? else {
        return Ok(None);
    };
    let mut addresses = Addresses::new(seg, col, leaf);
    addresses.limit = limit;
    if let Some(keep) = keep {
        let Some(last) = last_set(keep, seg.nsb) else {
            return Ok(Some(Vec::new()));
        };
        addresses.keep = Some((keep, last));
    }
    for &key in keys {
        point_probe(seg, col, leaf, key, |slot, pos| {
            if let Some(seen) = seen.as_deref_mut() {
                if bit_test(seen, pos) {
                    return Ok(());
                }
                seen[(pos / 64) as usize] |= 1 << (pos % 64);
            }
            if addresses.over { Ok(()) } else { addresses.add_slot(slot) }
        })?;
        if addresses.over {
            return Ok(None);
        }
    }
    Ok(Some(addresses.into_sorted()))
}
/// As [`find_addresses`], for a lookup of its own.
pub(crate) fn point_addresses(
    seg: Segment<'_>,
    col: c_int,
    keys: &[i64],
    keep: &[u64],
) -> Result<Option<Vec<u64>>, SiftError> {
    find_addresses(seg, col, keys, Some(keep), SIFT_CPOINT_MAX_ROWS as usize, None)
}
/// The rows that the slot lists, or `None` for a key that is dense or has over `room` rows.
fn slot_rows(
    seg: Segment<'_>,
    col: c_int,
    leaf: &PointLeafC,
    slot: u64,
    room: usize,
) -> Result<Option<Vec<u32>>, SiftError> {
    let total = seg.rows() as u32;
    let payload = slot as u32;
    if payload == SIFT_CPOINT_DENSE as u32 {
        return Ok(None);
    }
    let off = payload & !SIFT_CPOINT_LIST as u32;
    let rows = if (payload & SIFT_CPOINT_LIST as u32) == 0 {
        if room == 0 {
            return Ok(None);
        }
        vec![payload]
    } else if leaf.zrows {
        let Some((codes, _)) = read_codes(seg, col, leaf, off, u64::from(total - 1), room as u32)? else {
            return Ok(None);
        };
        codes.into_iter().map(|code| code as u32).collect()
    } else {
        let count = row_list_len(seg, col, leaf, off)? as usize;
        if count > room {
            return Ok(None);
        }
        let mut rows = vec![0; count];
        seg.read(word_at(leaf, off + 1), &mut rows)?;
        rows
    };
    if let Some(row) = rows.iter().find(|&&row| row >= total) {
        return Err(seg_corrupt(format!("The point directory of leaf {col} lists row {row} of {total}.")));
    }
    Ok(Some(rows))
}
/// The rows with one of `keys`, unless the directory does not list them all or they are too many.
pub(crate) fn point_rows(seg: Segment<'_>, col: c_int, keys: &[i64]) -> Result<Option<Vec<u32>>, SiftError> {
    let Some(leaf) = row_leaf(seg, col)? else {
        return Ok(None);
    };
    let (mut rows, mut over) = (Vec::with_capacity(16), false);
    for &key in keys {
        point_probe(seg, col, leaf, key, |slot, _| {
            if !over {
                match slot_rows(seg, col, leaf, slot, SIFT_CPOINT_MAX_ROWS as usize - rows.len())? {
                    Some(listed) => rows.extend(listed),
                    None => over = true,
                }
            }
            Ok(())
        })?;
        if over {
            return Ok(None);
        }
    }
    rows.sort_unstable();
    rows.dedup();
    Ok(Some(rows))
}
/// How a directory has a row.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Listing {
    Row,
    /// The key is dense: the directory does not list its rows.
    Dense,
}
/// How the directory has `row` under `key`.
pub(super) fn find_row(seg: Segment<'_>, col: c_int, key: i64, row: u32) -> Result<Option<Listing>, SiftError> {
    let Some(leaf) = row_leaf(seg, col)? else {
        return Ok(None);
    };
    let (mut listed, mut dense) = (false, false);
    point_probe(seg, col, leaf, key, |slot, _| {
        let payload = slot as u32;
        if payload == SIFT_CPOINT_DENSE as u32 {
            dense = true;
            return Ok(());
        }
        let off = payload & !SIFT_CPOINT_LIST as u32;
        listed |= if (payload & SIFT_CPOINT_LIST as u32) == 0 {
            payload == row
        } else if leaf.zrows {
            read_codes(seg, col, leaf, off, SIFT_CPOINT_SEG_ROWS - 1, u32::MAX)?
                .is_some_and(|(codes, _)| codes.binary_search(&u64::from(row)).is_ok())
        } else {
            let count = row_list_len(seg, col, leaf, off)?;
            let row_at = |i: usize| seg.read_one::<u32>(word_at(leaf, off + 1 + i as u32));
            let at = sift_host::sort::try_partition_point_usize(0, count as usize, |i| Ok(row_at(i)? < row))?;
            at < count as usize && row_at(at)? == row
        };
        Ok(())
    })?;
    Ok(if dense { Some(Listing::Dense) } else { listed.then_some(Listing::Row) })
}
/// Whether the directory lists each of `rows`, pairs of a key and an address.
pub(super) fn lists_all(seg: Segment<'_>, col: c_int, mut rows: Vec<(i64, u64)>) -> Result<bool, SiftError> {
    let Some(leaf) = address_leaf(seg, col)? else {
        return Ok(rows.is_empty());
    };
    rows.sort_unstable();
    for of_key in rows.chunk_by(|a, b| a.0 == b.0) {
        let mut addresses = Addresses::new(seg, col, leaf);
        point_probe(seg, col, leaf, of_key[0].0, |slot, _| addresses.add_slot(slot))?;
        let found = addresses.into_sorted();
        if of_key.iter().any(|(_, address)| found.binary_search(address).is_err()) {
            return Ok(false);
        }
    }
    Ok(true)
}
pub(super) unsafe fn copy_slice_to_host_out<T: Copy>(
    items: &[T],
    align: usize,
    out_ptr: *mut *mut T,
    out_len: *mut u32,
    out_ok: *mut bool,
) {
    unsafe {
        let cx = sift_r3_mcxt_current();
        let dst: *mut T = host_alloc(cx, items.len().max(1) * size_of::<T>(), align, false).cast();
        sift_pg_base::guard::write_slice(dst, items.as_ref());
        *out_ptr = dst;
        *out_len = items.len() as u32;
        *out_ok = true;
    }
}
