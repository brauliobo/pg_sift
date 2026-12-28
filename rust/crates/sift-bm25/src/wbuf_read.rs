//! Safe write-buffer page record parsing, verification, packing, bloom building,
//! and stage-slicing codecs (`src/bm25/wread.c`, `src/bm25/wbuf.c`).

use crate::SIFT_MAX_FIELDS;
use crate::wbuf_codec::{
    WBUF_DOC_HDR_SIZE, WBUF_POS_HAS_EMPTY, WBUF_POS_LEN_MASK, wbuf_bloom_add, wbuf_fdl_bytes,
    wbuf_pos_bmap_bytes, wbuf_rec_raw_size, wbuf_rec_size, wbuf_rec_size_pos,
};
use sift_abi::align::align4;
use sift_abi::bytes::u16_at;
use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;

pub(crate) const SIFT_WBUF_DELETED: u16 = 0x0001;
pub(crate) const SIFT_WBUF_CONT: u16 = 0x0002;
pub(crate) const SIFT_WBUF_FIELDDL: u16 = 0x0004;
pub(crate) const SIFT_WBUF_POS: u16 = 0x0008;
pub(crate) const WBUF_POS_RESERVED: u16 = 0x8000;
pub(crate) const SIFT_WBUFPAGE_WIDE: u16 = 0x0004;
pub const SIFT_WBUF_WIDE_WORDS: usize = 128;
/// `sizeof(SiftWbufPageHeaderData)`: 48 bytes (8-byte aligned).
pub const SIFT_WBUF_HDR_BASE: usize = 48;
/// `sizeof(SiftWbufWideHeaderData)`: 48 + 128 * 8 = 1072 bytes (8-byte aligned).
pub const SIFT_WBUF_HDR_WIDE: usize = SIFT_WBUF_HDR_BASE + SIFT_WBUF_WIDE_WORDS * 8;
/// `sizeof(SiftWbufFieldHeaderData)`: 1072 + 14 * 4 + 4 = 1132, plus 4 bytes trailing
/// 8-byte struct alignment padding = 1136 bytes.
pub const SIFT_WBUF_HDR_FIELD: usize = (SIFT_WBUF_HDR_WIDE + SIFT_MAX_FIELDS * 4 + 4 + 7) & !7;

const _: () = assert!(SIFT_WBUF_HDR_BASE == 48);
const _: () = assert!(SIFT_WBUF_HDR_WIDE == 1072);
const _: () = assert!(SIFT_WBUF_HDR_FIELD == 1136);

/// Sums bytes in `data` (LLVM auto-vectorizes cleanly to AVX2/NEON).
#[inline]
#[must_use]
pub(crate) fn wbuf_sum_u8(data: &[u8]) -> u32 {
    data.iter().map(|&b| u32::from(b)).sum()
}

#[inline]
fn read_varint_bounded(data: &[u8], pos: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    let mut s = 0u32;
    while *pos < data.len() {
        let b = data[*pos];
        *pos += 1;
        v |= u64::from(b & 0x7f) << s;
        if (b & 0x80) == 0 {
            return Some(v);
        }
        s += 7;
        if s >= 64 {
            return None;
        }
    }
    None
}

/// Decodes self-delimiting varint inline position record lengths for one wbuf record
/// (`src/bm25/wread.c:decode_pos_lens`). Pass `out = None` to validate only.
pub(crate) fn wbuf_decode_pos_lens(
    rec: &[u8],
    nterms: usize,
    nfields: usize,
    term_bytes: usize,
    mut out: Option<&mut [u16]>,
) -> Result<(), String> {
    let base = wbuf_rec_raw_size(nterms, term_bytes, nfields);
    if base + 2 > rec.len() {
        return Err("A write buffer record position header overruns page.".to_owned());
    }
    let hdr = u16_at(rec, base);
    let has_empty = (hdr & WBUF_POS_HAS_EMPTY) != 0;
    let pb = usize::from(hdr & WBUF_POS_LEN_MASK);
    let bmap_off = base + 2;
    let bmap_len = wbuf_pos_bmap_bytes(nterms, has_empty);
    let p_start = bmap_off + bmap_len;
    if p_start + pb > rec.len() {
        return Err("A write buffer record has a truncated position stream.".to_owned());
    }
    let bmap = &rec[bmap_off..p_start];
    let payload = &rec[p_start..p_start + pb];
    let mut at = 0usize;
    for i in 0..nterms {
        if has_empty && ((bmap[i >> 3] >> (i & 7)) & 1) == 0 {
            if let Some(ref mut dst) = out {
                dst[i] = 0;
            }
            continue;
        }
        let start = at;
        let Some(v0) = read_varint_bounded(payload, &mut at) else {
            return Err("A write buffer record has a truncated position stream.".to_owned());
        };
        if (v0 & 1) != 0 {
            let Some(cnt) = read_varint_bounded(payload, &mut at) else {
                return Err("A write buffer record has a truncated position count.".to_owned());
            };
            if cnt >= (payload.len() - at) as u64 {
                return Err("A write buffer record has a truncated position count.".to_owned());
            }
            for _ in 0..=cnt {
                if read_varint_bounded(payload, &mut at).is_none() {
                    return Err("A write buffer record has a truncated position delta.".to_owned());
                }
            }
        }
        if let Some(ref mut dst) = out {
            dst[i] = (at - start) as u16;
        }
    }
    if at != pb {
        return Err(format!(
            "A write buffer record lists {pb} position bytes but its terms consumed {at}."
        ));
    }
    Ok(())
}

/// Validated metadata of a single write-buffer document record.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct WbufParsedRec {
    pub tid_words: [u16; 3],
    pub flags: u16,
    pub nterms: u16,
    pub dl: u16,
    pub term_bytes: u16,
    pub nfields: u16,
    pub size: usize,
}

/// Validates and parses the record at `recs[pos..]` (`src/bm25/wread.c:rec_at`).
pub(crate) fn wbuf_parse_rec(recs: &[u8], pos: usize) -> Result<WbufParsedRec, String> {
    let used = recs.len();
    if pos + WBUF_DOC_HDR_SIZE > used {
        return Err(format!(
            "A record header at byte {pos} overruns the {used} used bytes of a write buffer page."
        ));
    }
    let rec = &recs[pos..];
    let tid_words = [u16_at(rec, 0), u16_at(rec, 2), u16_at(rec, 4)];
    let flags = u16_at(rec, 6);
    let nterms = u16_at(rec, 8);
    let dl = u16_at(rec, 10);
    let term_bytes = u16_at(rec, 12);
    let reserved = u16_at(rec, 14);
    let nfields = if (flags & SIFT_WBUF_FIELDDL) != 0 {
        reserved
    } else {
        0
    };
    if usize::from(nfields) > SIFT_MAX_FIELDS {
        return Err(format!(
            "A write buffer record has the lengths of {nfields} fields."
        ));
    }
    let raw = wbuf_rec_raw_size(
        usize::from(nterms),
        usize::from(term_bytes),
        usize::from(nfields),
    );
    let base = align4(raw);
    let has_pos = (flags & SIFT_WBUF_POS) != 0;
    if pos + (if has_pos { raw } else { base }) > used {
        return Err(format!(
            "A record of {base} bytes at byte {pos} overruns the {used} used bytes of a write buffer page."
        ));
    }
    let size = if has_pos {
        if pos + raw + 2 > used {
            return Err("A write buffer record position header overruns page.".to_owned());
        }
        let hdr = u16_at(rec, raw);
        if (hdr & WBUF_POS_RESERVED) != 0 {
            return Err(format!(
                "A write buffer record has invalid position header flags {hdr:x}."
            ));
        }
        let has_empty = (hdr & WBUF_POS_HAS_EMPTY) != 0;
        let pb = usize::from(hdr & WBUF_POS_LEN_MASK);
        let sz = align4(raw + 2 + wbuf_pos_bmap_bytes(usize::from(nterms), has_empty) + pb);
        if pos + sz > used {
            return Err(format!(
                "A record of {sz} bytes at byte {pos} overruns the {used} used bytes of a write buffer page."
            ));
        }
        sz
    } else {
        base
    };
    let hash_off = WBUF_DOC_HDR_SIZE + wbuf_fdl_bytes(usize::from(nfields));
    let len_off = hash_off + usize::from(nterms) * 5;
    let sum = wbuf_sum_u8(&rec[len_off..len_off + usize::from(nterms)]);
    if sum != u32::from(term_bytes) {
        return Err(format!(
            "A write buffer record lists {term_bytes} term bytes but its terms add up to {sum}."
        ));
    }
    Ok(WbufParsedRec {
        tid_words,
        flags,
        nterms,
        dl,
        term_bytes,
        nfields,
        size,
    })
}

/// Computes the byte size of an already-validated record at `rec[0..]`.
#[inline]
#[must_use]
pub(crate) fn wbuf_rec_size_of(rec: &[u8]) -> usize {
    let flags = u16_at(rec, 6);
    let nterms = usize::from(u16_at(rec, 8));
    let term_bytes = usize::from(u16_at(rec, 12));
    let nfields = if (flags & SIFT_WBUF_FIELDDL) != 0 {
        usize::from(u16_at(rec, 14))
    } else {
        0
    };
    let raw = wbuf_rec_raw_size(nterms, term_bytes, nfields);
    if (flags & SIFT_WBUF_POS) == 0 {
        return align4(raw);
    }
    let hdr = u16_at(rec, raw);
    let has_empty = (hdr & WBUF_POS_HAS_EMPTY) != 0;
    let pb = usize::from(hdr & WBUF_POS_LEN_MASK);
    align4(raw + 2 + wbuf_pos_bmap_bytes(nterms, has_empty) + pb)
}

/// Collects `(abs_offset, tid_words)` for every live, non-continuation doc on a page
/// (`src/bm25/wread.c:collect_docs`).
pub fn wbuf_collect_page_docs(recs: &[u8], hs: usize) -> Result<Vec<(usize, [u16; 3])>, String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < recs.len() {
        let parsed = wbuf_parse_rec(recs, pos)?;
        if (parsed.flags & (SIFT_WBUF_CONT | SIFT_WBUF_DELETED)) == 0 {
            out.push((hs + pos, parsed.tid_words));
        }
        pos += parsed.size;
    }
    Ok(out)
}

/// Verifies every record, doc/token/field total, and narrow/wide bloom filter of a wbuf data page
/// (`src/bm25/wread.c:verify_page`). Returns the count of live docs on the page.
pub fn wbuf_verify_page(
    page_data: &[u8],
    used: usize,
    hs: usize,
    has_field_totals: bool,
    seg_gen: u64,
    blk: u32,
) -> Result<u64, String> {
    if used < hs
        || page_data.len() < used
        || hs < SIFT_WBUF_HDR_BASE
        || (has_field_totals && hs < SIFT_WBUF_HDR_FIELD)
    {
        return Err(format!(
            "Write buffer block {blk} has invalid used length {used} (header {hs})."
        ));
    }
    let hdr_ndocs = u16_at(page_data, 4);
    let hdr_flags = u16_at(page_data, 6);
    let hdr_sum_dl = u32_at(page_data, 8);
    let mut hdr_bloom = [0u64; 4];
    for (i, slot) in hdr_bloom.iter_mut().enumerate() {
        *slot = u64_at(page_data, 16 + i * 8);
    }

    let recs = &page_data[hs..used];
    let mut pos = 0usize;
    let mut ndocs = 0u64;
    let mut sum_dl = 0u64;
    let mut nfdocs = 0u32;
    let mut sum_fdl = [0u32; SIFT_MAX_FIELDS];
    let mut bloom = [0u64; 4];
    let mut wide = [0u64; SIFT_WBUF_WIDE_WORDS];
    let mut live = 0u64;
    let valid_flags = SIFT_WBUF_DELETED | SIFT_WBUF_CONT | SIFT_WBUF_FIELDDL | SIFT_WBUF_POS;

    while pos < recs.len() {
        let parsed = wbuf_parse_rec(recs, pos)?;
        // PostgreSQL ItemPointerIsValid: ip_posid (tid_words[2]) != 0.
        if parsed.tid_words[2] == 0 || (parsed.flags & !valid_flags) != 0 {
            let blkno = (u32::from(parsed.tid_words[0]) << 16) | u32::from(parsed.tid_words[1]);
            let offno = parsed.tid_words[2];
            return Err(format!(
                "A record of write buffer {seg_gen} has tid ({blkno},{offno}) and flags {:x}.",
                parsed.flags
            ));
        }
        let rec = &recs[pos..pos + parsed.size];
        if (parsed.flags & SIFT_WBUF_POS) != 0 {
            wbuf_decode_pos_lens(
                rec,
                usize::from(parsed.nterms),
                usize::from(parsed.nfields),
                usize::from(parsed.term_bytes),
                None,
            )?;
        }
        let hash_off = WBUF_DOC_HDR_SIZE + wbuf_fdl_bytes(usize::from(parsed.nfields));
        for i in 0..usize::from(parsed.nterms) {
            let h = u32_at(rec, hash_off + i * 4);
            wbuf_bloom_add(&mut bloom, h);
            wbuf_bloom_add(&mut wide, h);
        }
        if (parsed.flags & SIFT_WBUF_CONT) == 0 {
            ndocs += 1;
            sum_dl += u64::from(parsed.dl);
            if parsed.nfields > 0 {
                nfdocs += 1;
                for (f, sum) in sum_fdl
                    .iter_mut()
                    .enumerate()
                    .take(usize::from(parsed.nfields))
                {
                    *sum += u32::from(u16_at(rec, WBUF_DOC_HDR_SIZE + f * 2));
                }
            }
            if (parsed.flags & SIFT_WBUF_DELETED) == 0 {
                live += 1;
            }
        }
        pos += parsed.size;
    }

    if ndocs != u64::from(hdr_ndocs) || sum_dl != u64::from(hdr_sum_dl) {
        return Err(format!(
            "Write buffer block {blk} holds {ndocs} docs and {sum_dl} tokens, its header {hdr_ndocs} and {hdr_sum_dl}."
        ));
    }
    if has_field_totals {
        // SiftWbufFieldHeaderData layout: wide (48 + 128*8 = 1072), sum_fdl[14] (56 bytes at 1072..1128),
        // nfdocs (4 bytes at 1128..1132), plus 4 bytes trailing alignment padding (1132..1136).
        let foff = SIFT_WBUF_HDR_WIDE;
        let hdr_nfdocs = u32_at(page_data, foff + SIFT_MAX_FIELDS * 4);
        let mut mismatch = hdr_nfdocs != nfdocs;
        for (f, &expected) in sum_fdl.iter().enumerate() {
            if u32_at(page_data, foff + f * 4) != expected {
                mismatch = true;
            }
        }
        if mismatch {
            return Err(format!(
                "Write buffer block {blk} has incorrect field length totals."
            ));
        }
    }
    for i in 0..4 {
        if (bloom[i] & !hdr_bloom[i]) != 0 {
            return Err(format!(
                "The bloom filter of write buffer block {blk} misses a term of its records."
            ));
        }
    }
    if (hdr_flags & SIFT_WBUFPAGE_WIDE) != 0 {
        for (i, &wbit) in wide.iter().enumerate() {
            let hw = u64_at(page_data, 48 + i * 8);
            if (wbit & !hw) != 0 {
                return Err(format!(
                    "The wide bloom filter of write buffer block {blk} misses a term of its records."
                ));
            }
        }
    }
    Ok(live)
}

/// Builds the 128-word wide bloom filter from existing page records plus optional extra term hashes
/// (`src/bm25/wbuf.c:wide_bloom`).
pub fn wbuf_build_wide_bloom(
    recs: &[u8],
    extra_hashes: &[u32],
    wide: &mut [u64; SIFT_WBUF_WIDE_WORDS],
) {
    wide.fill(0);
    let mut pos = 0usize;
    while pos < recs.len() {
        let rec = &recs[pos..];
        let flags = u16_at(rec, 6);
        let nterms = usize::from(u16_at(rec, 8));
        let nfields = if (flags & SIFT_WBUF_FIELDDL) != 0 {
            usize::from(u16_at(rec, 14))
        } else {
            0
        };
        let hash_off = WBUF_DOC_HDR_SIZE + wbuf_fdl_bytes(nfields);
        for i in 0..nterms {
            wbuf_bloom_add(wide, u32_at(rec, hash_off + i * 4));
        }
        pos += wbuf_rec_size_of(rec);
    }
    for &h in extra_hashes {
        wbuf_bloom_add(wide, h);
    }
}

/// Computes how many whole staged records fit in `room` bytes (`src/bm25/wbuf.c:stage_take`),
/// returning `(bytes_taken, ndocs, sum_dl)`.
#[must_use]
pub fn wbuf_stage_take(recs: &[u8], room: usize) -> (usize, u32, u32) {
    let mut pos = 0usize;
    let mut ndocs = 0u32;
    let mut sum_dl = 0u32;
    while pos < recs.len() {
        let rec = &recs[pos..];
        let sz = wbuf_rec_size_of(rec);
        if sz > room - pos {
            break;
        }
        ndocs += 1;
        sum_dl += u32::from(u16_at(rec, 10));
        pos += sz;
    }
    (pos, ndocs, sum_dl)
}

/// Accumulates per-field length totals from a packed buffer of wbuf records
/// (`src/bm25/wbuf.c:append_recs`), returning number of docs with field lengths.
pub fn wbuf_accum_recs_fields(recs: &[u8], sum_fdl: &mut [u32; SIFT_MAX_FIELDS]) -> u32 {
    let mut nfdocs = 0u32;
    let mut pos = 0usize;
    while pos < recs.len() {
        let rec = &recs[pos..];
        let flags = u16_at(rec, 6);
        let nf = if (flags & SIFT_WBUF_FIELDDL) != 0 {
            usize::from(u16_at(rec, 14))
        } else {
            0
        };
        if nf > 0 {
            nfdocs += 1;
            for (f, slot) in sum_fdl.iter_mut().take(nf).enumerate() {
                *slot += u32::from(u16_at(rec, WBUF_DOC_HDR_SIZE + f * 2));
            }
        }
        pos += wbuf_rec_size_of(rec);
    }
    nfdocs
}

/// One term entry to pack into a write-buffer document record.
#[derive(Copy, Clone, Debug)]
pub struct WbufPackTerm<'a> {
    pub hash: u32,
    pub tf: u8,
    pub term: &'a [u8],
    pub pos: &'a [u8],
}

#[derive(Debug)]
pub struct WbufPackPieceIntoArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub dst: &'a0 mut [u8],
    pub tid_words: [u16; 3],
    pub dl: u16,
    pub fdl: &'a1 [u16],
    pub cont: bool,
    pub terms: &'a2 [WbufPackTerm<'a3>],
    pub term_bytes: usize,
    pub store_pos: bool,
    pub pos_bytes: u32,
    pub has_empty: bool,
    pub bloom: &'a4 mut [u64; 4],
}
/// Packs one document piece into `dst` (which must have exact capacity `size`), updating `bloom`
/// (`src/bm25/wbuf.c:put_piece`). Returns bytes written.
pub fn wbuf_pack_piece_into(
    WbufPackPieceIntoArgs {
        dst,
        tid_words,
        dl,
        fdl,
        cont,
        terms,
        term_bytes,
        store_pos,
        pos_bytes,
        has_empty,
        bloom,
    }: WbufPackPieceIntoArgs<'_, '_, '_, '_, '_>,
) -> usize {
    let nf = if cont { 0 } else { fdl.len() };
    let n = terms.len();
    let size = if store_pos {
        wbuf_rec_size_pos(n, term_bytes, nf, pos_bytes as usize, has_empty)
    } else {
        wbuf_rec_size(n, term_bytes, nf)
    };
    dst[..size].fill(0);
    dst[0..2].copy_from_slice(&tid_words[0].to_le_bytes());
    dst[2..4].copy_from_slice(&tid_words[1].to_le_bytes());
    dst[4..6].copy_from_slice(&tid_words[2].to_le_bytes());
    let flags = (if cont {
        SIFT_WBUF_CONT
    } else if nf > 0 {
        SIFT_WBUF_FIELDDL
    } else {
        0
    }) | if store_pos { SIFT_WBUF_POS } else { 0 };
    dst[6..8].copy_from_slice(&flags.to_le_bytes());
    dst[8..10].copy_from_slice(&(n as u16).to_le_bytes());
    let rec_dl = if cont { 0 } else { dl };
    dst[10..12].copy_from_slice(&rec_dl.to_le_bytes());
    dst[12..14].copy_from_slice(&(term_bytes as u16).to_le_bytes());
    dst[14..16].copy_from_slice(&(nf as u16).to_le_bytes());

    for (f, &v) in fdl.iter().take(nf).enumerate() {
        let o = WBUF_DOC_HDR_SIZE + f * 2;
        dst[o..o + 2].copy_from_slice(&v.to_le_bytes());
    }
    let hash_off = WBUF_DOC_HDR_SIZE + wbuf_fdl_bytes(nf);
    let tf_off = hash_off + n * 4;
    let len_off = tf_off + n;
    let mut tb_off = len_off + n;
    for (i, t) in terms.iter().enumerate() {
        dst[hash_off + i * 4..hash_off + (i + 1) * 4].copy_from_slice(&t.hash.to_le_bytes());
        dst[tf_off + i] = t.tf;
        dst[len_off + i] = t.term.len() as u8;
        dst[tb_off..tb_off + t.term.len()].copy_from_slice(t.term);
        tb_off += t.term.len();
        wbuf_bloom_add(bloom, t.hash);
    }
    if store_pos {
        let hdr = (pos_bytes as u16) | if has_empty { WBUF_POS_HAS_EMPTY } else { 0 };
        dst[tb_off..tb_off + 2].copy_from_slice(&hdr.to_le_bytes());
        let bmap_off = tb_off + 2;
        let mut pdata_off = bmap_off + wbuf_pos_bmap_bytes(n, has_empty);
        for (i, t) in terms.iter().enumerate() {
            let pl = t.pos.len();
            if pl > 0 && pl <= usize::from(WBUF_POS_LEN_MASK) {
                if has_empty {
                    dst[bmap_off + (i >> 3)] |= 1u8 << (i & 7);
                }
                dst[pdata_off..pdata_off + pl].copy_from_slice(t.pos);
                pdata_off += pl;
            }
        }
    }
    size
}
