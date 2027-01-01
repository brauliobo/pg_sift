use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::consts::SIFT_SEC_FLAG_INLINE;
use crate::f2::storage::abi::granule::CChunkRef;
use crate::f2::storage::abi::granule_gp::{SIFT_CC_ALG_ZSTD, SIFT_CHUNK_ELEMS, SIFT_CHUNK_GROUP_SHIFT};
use crate::f2::storage::abi::plain::Plain;
use crate::f2::storage::abi::{PartSection, PartViewRef};
use crate::f2::storage::codec::blob::{sift_rs_cc_decode_strs_into, sift_rs_cc_strs_bytes};
use crate::f2::storage::common::{corrupt_err, maxalign_u64, scope_alloc, scope_free, unsupported_err};
use crate::f2::storage::granule::part::{
    CDictsEntry, CLazyGranule, CPartDict, CPartDicts, MIN_ZSTD_DICTIONARY_BYTES, PartAux, SEC_DICTS, SEC_GRANULE_DIR,
    SEC_GRANULES, SEC_TID_OFFSETS, SIFT_DICT_KIND_FSST, SIFT_DICT_KIND_STR, SIFT_DICT_KIND_ZSTD, SIFT_DICTS_CHUNK,
    SIFT_GRANULE_MAGIC, SIFT_GRANULE_ROWS, SIFT_IOS_SELECTIVE, SIFT_PAGE_PAYLOAD, SIFT_ZSTD_DICT_MAX_BYTES,
    sift_r3_gp_cache_stats_dict, sift_r3_gp_fsst_read_table, sift_r3_gp_phase_visit, sift_r3_gp_zstd_create_ddict_try,
};
use crate::f2::storage::l0::gbuf::{
    CByteRange, CSiftF2PartPin, sift_r3_gb_cache_commit, sift_r3_gb_cache_resync_cx, sift_r3_gb_cache_room,
    sift_r3_gb_pin_uncache,
};
use crate::f2::storage::part::base::api::open_part;
use crate::f2::storage::part::base::read::{alloc_bytes, keep_records};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::colz;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
pub(super) const GRANULE_BATCH_BYTES: usize = 64 << 20;
pub(super) use sift_abi::bytes::range_within;
fn outside(g: u32) -> SiftError {
    corrupt_err(format!("Granule {g} of the part is outside its section."))
}
pub(super) fn granule_hdrlen(part: PartViewRef<'_>) -> u32 {
    16 + (u32::from(part.ncols()) + 1) * 16
}
/// The chunk `i` of the granule whose record starts with `rec`.
pub(super) fn chunk_ref(rec: &[u8], i: usize) -> CChunkRef {
    let mut chunk = CChunkRef::default();
    chunk.as_bytes_mut().copy_from_slice(&rec[16 + i * 16..][..16]);
    chunk
}

/// The dictionaries of an open part. The part fills in each one when a read first needs it.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Dicts<'a> {
    raw: &'a CPartDicts,
}
impl<'a> Dicts<'a> {
    pub(crate) const fn as_ptr(&self) -> *const CPartDicts {
        self.raw
    }
    pub(crate) fn entries(&self) -> &'a [CDictsEntry] {
        // SAFETY: `part_dicts` made both arrays with `n` elements.
        unsafe { opt_slice(self.raw.dir, self.raw.n as usize) }
    }
    fn slot(&self, i: usize) -> *mut CPartDict {
        assert!(i < self.raw.n as usize);
        // SAFETY: as in `entries`.
        unsafe { self.raw.d.add(i) }
    }
    pub(super) fn get(&self, i: usize) -> CPartDict {
        // SAFETY: the slot was filled by `part_dicts`; no reference to it exists.
        unsafe { self.slot(i).read() }
    }
    fn set(&self, i: usize, dict: CPartDict) {
        // SAFETY: as in `get`.
        unsafe { self.slot(i).write(dict) };
    }
}

/// The strings of a decoded dictionary, one after the other, with the start of each one and the end of the last.
#[derive(Copy, Clone, Debug)]
pub(crate) struct StrDict<'a> {
    pub offsets: &'a [u32],
    pub bytes: &'a [u8],
}
impl<'a> StrDict<'a> {
    /// # Safety
    /// `read_dict` filled `d` with strings, and its memory lives for `'a`.
    pub(super) unsafe fn new(d: &CPartDict) -> Self {
        // SAFETY: `read_str_dict` wrote `n + 1` offsets, and the last one is the length of the strings.
        unsafe {
            let offsets = opt_slice(d.off, d.n as usize + 1);
            Self { offsets, bytes: opt_slice(d.bytes.cast::<u8>(), offsets[d.n as usize] as usize) }
        }
    }
    pub(crate) fn iter(&self) -> impl Iterator<Item = &'a [u8]> + use<'a> {
        let Self { offsets, bytes } = *self;
        offsets.windows(2).map(|pair| &bytes[pair[0] as usize..pair[1] as usize])
    }
}

/// Runs over the chunks of a dictionary of strings: checks them and returns the length of all strings, and writes the
/// strings with their offsets to `out` if it is given.
fn str_chunks(
    rel: &HostRel,
    sec: PartSection<'_>,
    e: &CDictsEntry,
    mut out: Option<(&mut [u32], &mut [u8])>,
    capacity: usize,
) -> Result<usize, SiftError> {
    sift_r3_gp_phase_visit(0);
    let nchunks = u32::from(e.nchunks & 0x0FFF);
    let (mut pos, mut total, mut used) = (0u64, 0u32, 0usize);
    for _ in 0..nchunks {
        if e.len - pos < 8 {
            return Err(corrupt_err("A dictionary of the part is cut short.".to_string()));
        }
        let head = sec.read_records::<u32>(rel, e.off + pos, 2)?;
        pos += 8;
        let (blen, nstr) = (head[0], head[1]);
        if maxalign_u64(u64::from(blen)) > e.len - pos || nstr > SIFT_DICTS_CHUNK.min(e.n - total) {
            return Err(corrupt_err("A chunk of a dictionary of the part does not fit it.".to_string()));
        }
        let mut blob = vec![0u8; (blen as usize).max(1)];
        sec.read_at(rel, e.off + pos, &mut blob[..blen as usize])?;
        let mut len = 0u32;
        // SAFETY: `blob` holds `blen` bytes.
        unsafe { sift_rs_cc_strs_bytes(blob.as_ptr(), blen as usize, nstr, &mut len)? };
        let len = len as usize;
        if len > capacity - used {
            return Err(corrupt_err("A dictionary of the part exceeds the maximum allocation size.".to_string()));
        }
        if let Some((offsets, bytes)) = &mut out {
            let offsets = &mut offsets[total as usize..=(total + nstr) as usize];
            let bytes = &mut bytes[used..=used + len];
            // SAFETY: the decoder writes `nstr + 1` offsets and at most `len + 1` bytes.
            unsafe {
                sift_rs_cc_decode_strs_into(
                    blob.as_ptr(),
                    blen as usize,
                    nstr,
                    ptr::null(),
                    offsets.as_mut_ptr(),
                    bytes.as_mut_ptr().cast(),
                    len + 1,
                )?;
            }
            for offset in offsets {
                *offset += used as u32;
            }
        }
        total += nstr;
        used += len;
        pos += maxalign_u64(u64::from(blen));
    }
    if total == 0 || total != e.n {
        return Err(corrupt_err(format!("A dictionary of the part holds {total} strings, its table says {}.", e.n)));
    }
    Ok(used)
}
fn read_str_dict(
    rel: &HostRel,
    sec: PartSection<'_>,
    dst: &HostMemCtx,
    e: &CDictsEntry,
    d: &mut CPartDict,
) -> Result<(), SiftError> {
    sift_r3_gp_phase_visit(1);
    let len = str_chunks(rel, sec, e, None, u32::MAX as usize)?;
    let noffsets = e.n as usize + 1;
    let bytes = noffsets * 4 + len + 1;
    let pin = sec.part().pin();
    // SAFETY: `pin` is null or the live pin of this part.
    unsafe {
        if !pin.is_null() && dst.as_ptr() == (*pin.cast::<CSiftF2PartPin>()).cx.cast() && !sift_r3_gb_cache_room(bytes)
        {
            sift_r3_gb_pin_uncache(pin.cast());
        }
    }
    let buf = alloc_bytes(Some(dst), bytes)?;
    // SAFETY: the memory was just allocated, aligned for `u32`, and nothing else names it.
    let (offsets, strings) = unsafe {
        let (offsets, strings) = (*buf).split_at_mut(noffsets * 4);
        (offsets.align_to_mut::<u32>().1, strings)
    };
    (d.off, d.bytes, d.n) = (offsets.as_mut_ptr(), strings.as_mut_ptr().cast(), e.n);
    str_chunks(rel, sec, e, Some((offsets, strings)), len)?;
    Ok(())
}
fn read_fsst_dict(dst: &HostMemCtx, table: &[u8], d: &mut CPartDict) -> Result<(), SiftError> {
    let damaged = || corrupt_err("The table of symbols of a column of the part is damaged.".to_string());
    let len = u32::try_from(table.len()).map_err(|_| damaged())?;
    let mut fsst = ptr::null_mut();
    // SAFETY: `table` holds `len` bytes.
    let nsym = sift_pg_base::guard::host_out(0u32, |output, eb| unsafe {
        sift_r3_gp_fsst_read_table(dst.as_ptr(), table.as_ptr(), len, &mut fsst, output, eb)
    })?;
    if fsst.is_null() {
        return Err(damaged());
    }
    d.fsst = fsst;
    d.n = nsym;
    Ok(())
}
fn read_zstd_dict(dst: &HostMemCtx, dict: &[u8], e: &CDictsEntry, d: &mut CPartDict) -> Result<(), SiftError> {
    if e.len != u64::from(e.n) || e.len < MIN_ZSTD_DICTIONARY_BYTES || e.len > SIFT_ZSTD_DICT_MAX_BYTES as u64 {
        return Err(corrupt_err(format!("The zstd dictionary of a column of the part has a length of {}.", e.len)));
    }
    let kept = keep_bytes(dst, dict)?;
    let mut ddict = ptr::null_mut();
    // SAFETY: `kept` holds `e.len` bytes that live as long as the dictionary; it is freed only when none was made.
    unsafe {
        let made = host_result!(sift_r3_gp_zstd_create_ddict_try(dst.as_ptr(), kept, e.len, &mut ddict));
        if made.is_err() || ddict.is_null() {
            scope_free(kept);
        }
        made?;
        if ddict.is_null() {
            if colz::available(SIFT_CC_ALG_ZSTD) {
                return Err(corrupt_err("The zstd dictionary of a column of the part does not load.".to_string()));
            }
            return Err(unsupported_err(
                "sift part requires zstd dictionary support",
                "Install, on every node that reads the index, the pg_sift release that wrote it (built with zstd).",
            ));
        }
    }
    d.zstd_ddict = ddict;
    d.bytes = kept;
    d.n = e.n;
    Ok(())
}
fn keep_bytes(cx: &HostMemCtx, bytes: &[u8]) -> Result<*mut c_char, SiftError> {
    let kept = alloc_bytes(Some(cx), bytes.len())?;
    // SAFETY: the memory was just allocated and nothing else names it.
    unsafe { &mut *kept }.copy_from_slice(bytes);
    Ok(kept.cast())
}
/// Reads and decodes one dictionary into `cx`.
pub(super) fn read_dict(
    rel: &HostRel,
    sec: PartSection<'_>,
    cx: &HostMemCtx,
    e: &CDictsEntry,
    mut d: CPartDict,
) -> Result<CPartDict, SiftError> {
    let kind = u16::from(d.kind);
    if kind == SIFT_DICT_KIND_STR {
        read_str_dict(rel, sec, cx, e, &mut d)?;
        return Ok(d);
    }
    let mut bytes = vec![0u8; e.len as usize];
    sec.read_at(rel, e.off, &mut bytes)?;
    match kind {
        SIFT_DICT_KIND_FSST => read_fsst_dict(cx, &bytes, &mut d)?,
        SIFT_DICT_KIND_ZSTD => read_zstd_dict(cx, &bytes, e, &mut d)?,
        _ => {}
    }
    Ok(d)
}
fn check_dicts(part: PartViewRef<'_>, size: u64, entries: &[CDictsEntry]) -> Result<(), SiftError> {
    let first = 8 + size_of_val(entries) as u64;
    for e in entries {
        if e.col >= part.ncols() || e.off < first || e.off > size || e.len > size - e.off {
            return Err(corrupt_err("A dictionary of the part lies outside its section.".to_string()));
        }
        let kind = e.nchunks >> 12;
        if kind > SIFT_DICT_KIND_ZSTD {
            return Err(corrupt_err(format!(
                "A dictionary of the part is of the kind {kind}, which this release does not know."
            )));
        }
    }
    Ok(())
}
/// The dictionaries of the part, read on the first use; `None` when it has none.
pub(crate) fn part_dicts<'a>(rel: &HostRel, part: PartViewRef<'a>) -> Result<Option<Dicts<'a>>, SiftError> {
    if let Some(raw) = part.dicts() {
        return Ok(Some(Dicts { raw }));
    }
    let Some(sec) = part.section(SEC_DICTS) else { return Ok(None) };
    let short = || corrupt_err("The dictionaries of the part are shorter than their table.".to_string());
    let size = sec.entry().len;
    if size < 8 {
        return Err(short());
    }
    let n = sec.read_records::<u32>(rel, 0, 1)?[0];
    if n > u32::from(part.ncols()) || u64::from(n) * size_of::<CDictsEntry>() as u64 > size - 8 {
        return Err(short());
    }
    let entries = sec.read_records::<CDictsEntry>(rel, 8, n as usize)?;
    check_dicts(part, size, &entries)?;
    Ok(Some(Dicts { raw: part.keep_dicts(&entries)? }))
}
/// The dictionary of strings of one column, decoded on the first use.
pub(crate) fn part_str_dict<'a>(
    rel: &HostRel,
    part: PartViewRef<'a>,
    col: c_int,
) -> Result<Option<StrDict<'a>>, SiftError> {
    let dict = part_dict_load(rel, part, col, SIFT_DICT_KIND_STR)?;
    // SAFETY: a loaded dictionary is null or was filled by `read_dict`, and stays in the memory of the open part.
    Ok(unsafe { dict.as_ref().map(|d| StrDict::new(d)) })
}
/// The dictionary of one column, decoded on the first use.
pub(super) fn part_dict_load(
    rel: &HostRel,
    part: PartViewRef<'_>,
    col: c_int,
    kind: u16,
) -> Result<*const CPartDict, SiftError> {
    let (Some(dicts), Some(sec)) = (part_dicts(rel, part)?, part.section(SEC_DICTS)) else {
        return Ok(ptr::null());
    };
    for (i, e) in dicts.entries().iter().enumerate() {
        let d = dicts.get(i);
        if i32::from(d.col) != col || u16::from(d.kind) != kind {
            continue;
        }
        let held = d.n != 0;
        // SAFETY: the counter takes a flag.
        unsafe { sift_r3_gp_cache_stats_dict(held) };
        if held {
            return Ok(dicts.slot(i));
        }
        let cx = part.context();
        dicts.set(i, read_dict(rel, sec, cx, e, d)?);
        // SAFETY: the context and the pin are those of this open part.
        unsafe {
            sift_r3_gb_cache_resync_cx(cx.as_ptr().cast());
            if !sift_r3_gb_cache_commit() && !part.pin().is_null() {
                sift_r3_gb_pin_uncache(part.pin().cast());
            }
        }
        return Ok(dicts.slot(i));
    }
    Ok(ptr::null())
}
#[inline]
fn granule_prefix_len(base: u64, hdrlen: u32, len: u32) -> u32 {
    let rem = (SIFT_PAGE_PAYLOAD as u64) - ((base + hdrlen as u64 - 1) % (SIFT_PAGE_PAYLOAD as u64)) - 1;
    hdrlen + ((len - hdrlen) as u64).min(rem) as u32
}
pub(super) fn read_granule_ranges(
    rel: &HostRel,
    part: PartViewRef<'_>,
    ranges: &mut [CByteRange],
    rec: &mut [u8],
) -> Result<(), SiftError> {
    if ranges.len() > 1 {
        sift_host::sort::sort_unstable_by_key(&mut ranges[..], |r| r.off);
    }
    let coalesce_page = part.wide().is_none() && part.remote().is_none();
    let mut nr = 0usize;
    for i in 0..ranges.len() {
        let cur = ranges[i];
        if nr > 0 {
            let prev = &mut ranges[nr - 1];
            let prev_end = prev.off + prev.len as u64;
            if cur.off <= prev_end
                || (coalesce_page
                    && (cur.off / (SIFT_PAGE_PAYLOAD as u64)) == ((prev_end - 1) / (SIFT_PAGE_PAYLOAD as u64)))
            {
                let new_end = prev_end.max(cur.off + cur.len as u64);
                prev.len = (new_end - prev.off) as u32;
                continue;
            }
        }
        ranges[nr] = cur;
        nr += 1;
    }
    if nr == 0 {
        return Ok(());
    }
    part.read_ranges(rel, &ranges[..nr], rec, SIFT_IOS_SELECTIVE)
}
/// What the part keeps for its granules, made on the first use.
pub(super) fn part_aux<'a>(part: PartViewRef<'a>) -> Result<&'a PartAux<'a>, SiftError> {
    let slot = part.aux_slot();
    // SAFETY: the slot is null or holds what this function put there: a value in the context of the part whose
    // references all point into that context.
    unsafe {
        if (*slot).is_null() {
            let aux = alloc_bytes(Some(part.context()), size_of::<PartAux<'a>>())?.cast::<PartAux<'a>>();
            aux.write(PartAux::default());
            *slot = aux.cast();
        }
        Ok(&*(*slot).cast())
    }
}
/// The end of the `_tid` chunk in each granule.
pub fn part_tid_ends<'a>(rel: &HostRel, part: PartViewRef<'a>) -> Result<&'a [u32], SiftError> {
    let kept = &part_aux(part)?.tid_ends;
    if let Some(ends) = kept.get() {
        return Ok(ends);
    }
    let ng = part.ngranules() as usize;
    let Some(sec) = part.section(SEC_TID_OFFSETS).filter(|s| s.entry().len == ng as u64 * 4) else {
        return Err(corrupt_err("The part has no _tid offset for each of its granules.".to_string()));
    };
    let ends = keep_records(part.context(), &sec.read_records::<u32>(rel, 0, ng)?)?;
    Ok(kept.get_or_init(|| ends))
}
pub(super) fn part_read_gdesc(rel: &HostRel, part: PartViewRef<'_>, g: u32) -> Result<CGranuleDesc, SiftError> {
    let ng = part.ngranules();
    let Some(sec) = part.section(SEC_GRANULE_DIR).filter(|s| g < ng && s.entry().len == u64::from(ng) * 64) else {
        return Err(corrupt_err(format!("The granule directory of the part does not hold granule {g}.")));
    };
    let mut d = CGranuleDesc::default();
    sec.read_at(rel, u64::from(g) * 64, d.as_bytes_mut())?;
    Ok(d)
}
pub(super) fn lazy_granule_init(
    part: PartViewRef<'_>,
    g: u32,
    gd: &CGranuleDesc,
    lg: &mut CLazyGranule,
) -> Result<(), SiftError> {
    {
        let sec = granule_section(part, gd).ok_or_else(|| outside(g))?;
        let nchunks = u32::from(part.ncols()) + 1;
        let hdrlen = granule_hdrlen(part);
        let data_len = gd.data_len;
        let base = sec.entry().off + gd.data_off;
        let prefix_len = if part.remote().is_some() || part.wide().is_some() {
            hdrlen
        } else if (data_len as u64) <= (SIFT_PAGE_PAYLOAD as u64) * 2 {
            data_len
        } else {
            granule_prefix_len(base, hdrlen, data_len)
        };
        lg.part = part.as_ptr().cast();
        lg.gd = *gd;
        lg.base = base;
        lg.prefix_len = prefix_len;
        lg.nchunks = nchunks;
        lg.loaded = scope_alloc(nchunks as usize, true)?.cast();
        Ok(())
    }
}
pub(super) fn lazy_chunk_ref(
    lg: &CLazyGranule,
    hdrlen: u32,
    chunk: c_int,
) -> Result<Option<(CChunkRef, u64)>, SiftError> {
    unsafe {
        if chunk < 0 || (chunk as u32) >= lg.nchunks {
            return Err(corrupt_err(format!("Chunk {chunk} is not in a granule of {} chunks.", lg.nchunks)));
        }
        if sift_pg_base::guard::opt_slice(lg.loaded, lg.nchunks as usize)[chunk as usize] {
            return Ok(None);
        }
        let r = chunk_ref(lazy_rec(lg), chunk as usize);
        let end = (r.off as u64) + (r.len as u64);
        if end > lg.gd.data_len as u64 || r.off < hdrlen {
            return Err(corrupt_err(format!("Chunk {chunk} of a granule lies outside it.")));
        }
        Ok(Some((r, end)))
    }
}
pub(super) fn lazy_load_impl(
    rel: &HostRel,
    lg: &mut CLazyGranule,
    chunks: *const c_int,
    n: c_int,
) -> Result<u64, SiftError> {
    unsafe {
        let hdrlen = 16 + lg.nchunks * 16;
        let mut ranges = Vec::with_capacity(n.max(1) as usize);
        let mut bytes = 0u64;
        for &ci in sift_pg_base::guard::opt_slice(chunks, n.max(0) as usize) {
            let Some((r, end)) = lazy_chunk_ref(lg, hdrlen, ci)? else {
                continue;
            };
            sift_pg_base::guard::opt_slice_mut(lg.loaded, lg.nchunks as usize)[ci as usize] = true;
            let from = r.off.max(lg.prefix_len);
            if (from as u64) < end {
                ranges.push(CByteRange { off: lg.base + from as u64, len: (end - from as u64) as u32, dst_off: from });
                bytes += end - from as u64;
            }
        }
        read_granule_ranges(rel, open_part(lg.part.cast())?, &mut ranges, lazy_rec(lg))?;
        Ok(bytes)
    }
}
/// The record of the granule that a lazy read fills.
///
/// # Safety
/// `lg` was opened: `rec` holds `gd.data_len` bytes, and nothing else borrows them.
pub(super) unsafe fn lazy_rec<'a>(lg: &CLazyGranule) -> &'a mut [u8] {
    unsafe { opt_slice_mut(lg.rec.cast(), lg.gd.data_len as usize) }
}
/// The chunks to read for the wanted columns: `_tid`, each column, and the lengths of its group for elements.
fn wanted_chunks(rec: &[u8], want: &[bool]) -> Vec<bool> {
    let mut take = vec![false; want.len() + 1];
    take[0] = true;
    for c in (1..take.len()).filter(|&c| want[c - 1]) {
        take[c] = true;
        let flags = chunk_ref(rec, c).flags;
        let group = usize::from(flags >> SIFT_CHUNK_GROUP_SHIFT) + 1;
        if (flags & SIFT_CHUNK_ELEMS) != 0 && group < want.len() + 1 {
            take[group] = true;
        }
    }
    take
}
/// Reads the granule `g` into `rec`; with `want`, only the chunks of the wanted columns.
pub(super) fn read_granule_into(
    rel: &HostRel,
    part: PartViewRef<'_>,
    g: u32,
    want: Option<&[bool]>,
    d: &CGranuleDesc,
    rec: &mut [u8],
) -> Result<(), SiftError> {
    let sec = granule_section(part, d).ok_or_else(|| outside(g))?;
    let base = sec.entry().off + d.data_off;
    let inline = (sec.entry().flags & SIFT_SEC_FLAG_INLINE) != 0;
    let hdrlen = granule_hdrlen(part);
    let prefix = if want.is_none() || inline {
        d.data_len
    } else if part.remote().is_none() && part.wide().is_none() {
        granule_prefix_len(base, hdrlen, d.data_len)
    } else {
        hdrlen
    };
    let head = &mut rec[..prefix as usize];
    if inline {
        sec.read_at(rel, d.data_off, head)?;
    } else {
        part.read_bytes(rel, base, head)?;
    }
    let Some(want) = want else { return Ok(()) };
    if !granule_head_ok(part, rec, d) {
        return Err(corrupt_err(format!("Granule {g} of the part does not start with its header.")));
    }
    let take = wanted_chunks(rec, want);
    let mut ranges = Vec::with_capacity(take.len());
    for c in (0..take.len()).filter(|&c| take[c]) {
        let r = chunk_ref(rec, c);
        let end = u64::from(r.off) + u64::from(r.len);
        if end > u64::from(d.data_len) || r.off < hdrlen {
            return Err(corrupt_err(format!("Chunk {c} of granule {g} lies outside it.")));
        }
        let from = r.off.max(prefix);
        if u64::from(from) < end {
            ranges.push(CByteRange { off: base + u64::from(from), len: (end - u64::from(from)) as u32, dst_off: from });
        }
    }
    read_granule_ranges(rel, part, &mut ranges, rec)
}
/// The section of the granules if the granule `gd` lies in it.
pub fn granule_section<'a>(part: PartViewRef<'a>, gd: &CGranuleDesc) -> Option<PartSection<'a>> {
    part.section(SEC_GRANULES).filter(|sec| {
        range_within(gd.data_off, u64::from(gd.data_len), sec.entry().len)
            && granule_hdrlen(part) <= gd.data_len
            && gd.nrows > 0
            && u32::from(gd.nrows) <= SIFT_GRANULE_ROWS as u32
    })
}
/// Whether `rec` starts with the header of the granule `gd`.
pub fn granule_head_ok(part: PartViewRef<'_>, rec: &[u8], gd: &CGranuleDesc) -> bool {
    let half = |at: usize| u16::from_ne_bytes([rec[at], rec[at + 1]]);
    rec[..4] == SIFT_GRANULE_MAGIC.to_ne_bytes() && half(6) == part.ncols() + 1 && half(4) == gd.nrows
}
