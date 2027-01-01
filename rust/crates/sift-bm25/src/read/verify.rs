use super::{Liveness, Postings, SbDocs, Segment, SegmentMeta, StoredLiveness};
use crate::abi_consts::SIFT_SEG_DIRTY;
use crate::dict::{
    SIFT_DICT_BLOCK, SIFT_TERM_ALL_TF1, SIFT_TERM_BMW128, SIFT_TERM_INLINE, SIFT_TERM_POS, SIFT_TERM_SPARSE,
};
use crate::seg_abi_consts::{SIFT_SEGFMT_F21, SIFT_SEGFMT_LIVEROWS, SIFT_SEGFMT_PACKED};
use crate::segment::masks::{has_page, pages_before, pages_of, rows_of};
use crate::walk_verify::{
    CDfClassStats, CPartStats, account_df_class, df_class, verify_group_bounds, walk_account_term, walk_check_dl_row,
    walk_check_tids, walk_finalize_parts, walk_term_prefix,
};
use crate::{SIFT_BLK_PAGES, SIFT_FIELD_BASE, SIFT_PREFIX_SEP, SIFT_SB_PAGES};
use sift_abi::engine::CSiftSegEntry;
use sift_host::SiftError;
use sift_page::{ByteSource, PageSource};

/// Counts and byte totals obtained by checking the stored data.
#[derive(Debug, Default)]
pub struct VerifiedSegment {
    pub live_docs: u64,
    pub terms: u64,
    pub postings: u64,
    pub dict_bytes: u64,
    pub parts: CPartStats,
    pub classes: [CDfClassStats; 9],
}

fn invalid(detail: impl Into<String>) -> SiftError {
    SiftError::corrupt_index(detail)
}

/// Checks the manifest, live documents, field lengths, dictionary, posting bounds and positions.
pub fn verify_segment<S: PageSource + Clone>(
    source: S,
    entry: &CSiftSegEntry,
    k1: f32,
    b: f32,
    position_gaps: bool,
) -> Result<VerifiedSegment, SiftError> {
    let meta = SegmentMeta::open(source.clone(), entry)?;
    let h = &meta.header;
    let mut live = StoredLiveness::for_verification(source.clone(), &meta)?;
    let mut docs = Segment::new(source.clone(), &meta)?;
    let mut dictionary = Segment::new(source.clone(), &meta)?;
    let mut reader = Segment::new(source, &meta)?;
    let mut result = VerifiedSegment::default();
    let (dead, dead_dl) = documents(&mut docs, &mut live, &mut result.parts)?;
    result.live_docs = h.ndocs - dead;
    let mut terms = dictionary.terms()?;
    let fst = terms.fst_bytes();
    result.dict_bytes = h.dict.len + h.dict_index.len + u64::from(h.dict_root_len) * 8 + fst;
    let mut previous = None::<Vec<u8>>;
    let mut slots = 0u32;
    loop {
        let first = result.terms.is_multiple_of(SIFT_DICT_BLOCK as u64);
        if first && result.terms < h.nterms && meta.format >= SIFT_SEGFMT_LIVEROWS {
            terms.verify_block_slot(result.terms / SIFT_DICT_BLOCK as u64, slots)?;
        }
        let Some((name, info)) = terms.next()? else { break };
        let shared = walk_term_prefix(previous.as_deref(), name, true, first)
            .ok_or_else(|| invalid("Dictionary terms out of order."))?;
        let m = info.meta;
        if name.is_empty() || m.df == 0 || u64::from(m.df) > h.ndocs || result.terms >= h.nterms {
            return Err(invalid("Invalid term or document frequency."));
        }
        let field = name[0].checked_sub(SIFT_FIELD_BASE).map(usize::from).filter(|&f| {
            meta.format >= crate::seg_abi_consts::SIFT_SEGFMT_FIELDLIVE
                && meta.fields.as_ref().is_some_and(|t| f < t.sum_dl.len())
        });
        let avgdl = match (&meta.fields, field) {
            (Some(t), Some(f)) => (t.sum_dl[f] as f64 / h.ndocs as f64) as f32,
            _ => h.avgdl_ref,
        };
        let inline = m.flags & SIFT_TERM_INLINE != 0;
        if !inline
            && (m.post_off < h.postings.off
                || m.post_off.checked_add(m.post_len).is_none_or(|end| end > h.postings.off + h.postings.len))
        {
            return Err(invalid("Posting outside the postings section."));
        }
        let mut postings = reader.postings_here(info)?;
        let mut sidecars = super::postings::Sidecars::default();
        let mut next = 0;
        let mut count = 0;
        let mut prior = 0;
        let mut dead_postings = 0;
        while let Some(bound) = postings.peek_bounds(next)? {
            let mut group = postings.seek(next)?.ok_or_else(|| invalid("Missing posting group."))?;
            let g = group.documents();
            let sb = g.sb;
            let keys: Vec<_> = g.keys().collect();
            let n = keys.len() as u32;
            if sb < next
                || bound.gid != sb
                || n == 0
                || g.count != n
                || g.rank != count
                || n > m.df - count
                || walk_check_tids(&keys, sb, count, prior).is_err()
            {
                return Err(invalid("Postings out of order or inconsistent with group bounds and document frequency."));
            }
            let tf = group.frequencies(0, n)?.to_vec();

            let mut chunk =
                docs.docs_from(sb)?.filter(|d| d.sb == sb).ok_or_else(|| invalid("Posting in missing superblock."))?;
            let mut kept = chunk.rows().to_vec();
            if !live.is_clean(sb)? {
                live.retain(sb, chunk.pages(), &mut kept)?;
            }
            let mut lengths = Vec::with_capacity(keys.len());
            for (j, &key) in keys.iter().enumerate() {
                let (page, off) = location(key)?;
                let bit = 1u64 << (off % 64);
                let i = pages_before(chunk.pages(), page);
                if !has_page(chunk.pages(), page) || chunk.rows()[i][off / 64] & bit == 0 {
                    return Err(invalid("Posting at an absent document."));
                }
                dead_postings += u32::from(kept[i][off / 64] & bit == 0);
                let dl = length(&mut chunk, page, off, None)?;
                if m.flags & SIFT_TERM_POS != 0 {
                    group.check_position(j as u32, tf[j], dl, position_gaps || meta.fields.is_some())?;
                }
                lengths.push(if field.is_some() { length(&mut chunk, page, off, field)? } else { dl });
            }
            verify_group_bounds(k1, b, avgdl, &keys, &tf, &lengths, m.max_bound, bound.bound, &bound.blk_bound)
                .map_err(|(j, ub)| invalid(format!("Posting {} exceeds its score bounds ({ub}).", keys[j])))?;
            group.verify_sidecars(&mut sidecars, &keys, &tf, &bound.blk_bound)?;
            prior = keys[keys.len() - 1];
            count += n;
            next = sb.checked_add(1).ok_or_else(|| invalid("Superblock out of range."))?;
        }
        if count != m.df || postings.remaining_positions() != 0 {
            return Err(invalid("Posting count or position byte count mismatch."));
        }
        if !inline && meta.format >= SIFT_SEGFMT_LIVEROWS {
            live.verify_slot(slots, dead_postings)?;
            slots += 1;
        }
        postings.verify_tf_end(&sidecars)?;
        account(&mut result, &postings, meta.format, shared, name.len())?;
        let prev = previous.get_or_insert_with(Vec::new);
        prev.clear();
        prev.extend_from_slice(name);
    }
    if result.terms != h.nterms {
        return Err(invalid("Dictionary term count differs from the header."));
    }
    live.verify_totals(entry.flags & SIFT_SEG_DIRTY != 0, dead, dead_dl, slots)?;
    walk_finalize_parts(
        &mut result.parts,
        h.docmap.off,
        h.docmap.len,
        meta.dir_off,
        meta.recs_end,
        h.dict.len,
        h.dict_index.len,
        h.dict_root_len.into(),
        fst,
    );
    if let Some(totals) = &meta.fields {
        verify_fields(&mut docs, &mut dictionary, &mut reader, totals)?;
    }
    Ok(result)
}

fn location(key: u64) -> Result<(usize, usize), SiftError> {
    let offset = (key & 0xffff) as usize;
    if !(1..=crate::abi_consts::SIFT_MAX_OFFSET).contains(&offset) {
        return Err(invalid("Invalid document offset."));
    }
    Ok(((key >> 16) as usize & (SIFT_SB_PAGES - 1), offset - 1))
}

fn length<B: ByteSource>(
    docs: &mut SbDocs<'_, B>,
    page: usize,
    off: usize,
    field: Option<usize>,
) -> Result<u16, SiftError> {
    let (block, pg) = (page / SIFT_BLK_PAGES, page % SIFT_BLK_PAGES);
    let rows = match field {
        Some(f) => docs.field_lengths(f, block, 1 << pg)?,
        None => docs.lengths(block, 1 << pg)?,
    };
    rows.row(pg).and_then(|r| r.get(off)).copied().ok_or_else(|| invalid("Missing document length."))
}

fn account<B: ByteSource>(
    result: &mut VerifiedSegment,
    post: &Postings<B>,
    format: u8,
    shared: usize,
    len: usize,
) -> Result<(), SiftError> {
    let m = post.term();
    let (ng, nrows, extra) = post.accounting();
    let wide = format >= SIFT_SEGFMT_F21;
    if m.flags & SIFT_TERM_INLINE == 0 {
        let pos = if m.flags & SIFT_TERM_POS != 0 { m.pos_len } else { 0 };
        let side = m
            .post_len
            .checked_sub(m.codec_len)
            .and_then(|n| n.checked_sub(pos))
            .ok_or_else(|| invalid("Invalid posting length."))?;
        let dir = if wide { 24 + 16 * u64::from(ng) } else { 20 + 12 * u64::from(ng) };
        let df = u64::from(m.df);
        let tf = if m.flags & SIFT_TERM_ALL_TF1 != 0 { 0 } else { df.div_ceil(8) + u64::from(m.nnib).div_ceil(2) };
        let bmw = if m.flags & SIFT_TERM_BMW128 != 0 { df.div_ceil(128) * 4 } else { 0 };
        let need = crate::varint::align4(m.codec_len) - m.codec_len
            + 12 * u64::from(ng)
            + crate::SIFT_BLKS_PER_SB as u64 * u64::from(nrows)
            + extra
            + tf
            + bmw;
        if (m.flags & SIFT_TERM_SPARSE == 0 && m.codec_len < dir) || (side != 0 && side < need) {
            return Err(invalid("Invalid posting sidecar length."));
        }
    }
    walk_account_term(
        &mut result.parts,
        format >= SIFT_SEGFMT_PACKED,
        wide,
        shared,
        len,
        m.flags,
        m.df,
        m.nnib,
        m.post_len,
        m.codec_len,
        m.pos_len,
        m.inline_keys[0],
        m.inline_keys[1],
        ng,
        nrows,
        extra,
    );
    account_df_class(&mut result.classes[df_class(m.df) as usize], m.df, m.flags, m.codec_len, m.post_len, m.pos_len);
    result.terms += 1;
    result.postings += u64::from(m.df);
    Ok(())
}

fn documents<S: PageSource + Clone>(
    docs: &mut Segment<S, &SegmentMeta>,
    live: &mut StoredLiveness<S, &SegmentMeta>,
    parts: &mut CPartStats,
) -> Result<(u64, u64), SiftError> {
    let (mut count, mut sum, mut dead, mut dead_dl) = (0, 0, 0, 0);
    for i in 0..docs.meta().dir.len() {
        let meta = docs.meta();
        let entry = meta.dir[i];
        parts.docmap_presence += meta.record_end(i) - entry.off;
        let mut chunk = docs.docs_from(entry.sb)?.ok_or_else(|| invalid("Missing document record."))?;
        let kept = live.verified_rows(entry.sb, *chunk.pages(), chunk.rows())?;
        let code = chunk.row_code();
        for (i, page) in pages_of(*chunk.pages()).enumerate() {
            let mask = chunk.rows()[i];
            let pg = page % SIFT_BLK_PAGES;
            let lengths = chunk.lengths(page / SIFT_BLK_PAGES, 1 << pg)?;
            let row = lengths.row(pg).ok_or_else(|| invalid("Missing document length row."))?;
            walk_check_dl_row(&mask, row, true, &mut count, &mut sum)
                .map_err(|_| invalid("Absent slot has a document length."))?;
            let bytes = crate::segment::dl_row_bytes(code, row.len()) as u64;
            parts.docmap_dl += bytes;
            parts.docmap_presence = parts
                .docmap_presence
                .checked_sub(bytes)
                .ok_or_else(|| invalid("Document lengths exceed the document map."))?;
            for off in rows_of(&mask) {
                if kept[i][off / 64] & (1 << (off % 64)) == 0 {
                    dead += 1;
                    dead_dl += u64::from(row[off]);
                }
            }
        }
    }
    let h = &docs.meta().header;
    if (count, sum) != (h.ndocs, h.sum_dl) {
        return Err(invalid("Document or token count differs from the segment header."));
    }
    Ok((dead, dead_dl))
}

fn verify_fields<S: PageSource + Clone>(
    docs: &mut Segment<S, &SegmentMeta>,
    dict: &mut Segment<S, &SegmentMeta>,
    reader: &mut Segment<S, &SegmentMeta>,
    totals: &super::FieldTotals,
) -> Result<(), SiftError> {
    // Read each field dictionary once per batch of up to a million documents.
    for (field, &expected) in totals.sum_dl.iter().enumerate() {
        let mut sum = 0;
        let mut nonzero = 0;
        let prefix = SIFT_FIELD_BASE + field as u8;
        let mut start = 0;
        while let Some(entry) = docs.meta().dir.get(start) {
            let meta = docs.meta();
            let base = meta.rank(start);
            let end = (start + 1..meta.dir.len())
                .find(|&i| meta.rank(i) + u64::from(meta.dir[i].ndocs) - base > 1 << 20)
                .unwrap_or(meta.dir.len());
            let first = entry.sb;
            let last = meta.dir[end - 1];
            let mut want = vec![0u16; (meta.rank(end - 1) + u64::from(last.ndocs) - base) as usize];
            let mut terms = dict.terms_from(&[prefix])?;
            while let Some((name, info)) = terms.next()? {
                if name.first() != Some(&prefix) {
                    break;
                }
                if name.len() < 2 || name[1] == SIFT_PREFIX_SEP {
                    continue;
                }
                let mut postings = reader.postings_here(info)?;
                let mut next = first;
                while let Some(mut group) = postings.seek(next)?.filter(|g| g.documents().sb <= last.sb) {
                    let sb = group.documents().sb;
                    let mut chunk = docs
                        .docs_from(sb)?
                        .filter(|c| c.sb == sb)
                        .ok_or_else(|| invalid("Missing field superblock."))?;
                    next = sb + 1;
                    let keys: Vec<_> = group.documents().keys().collect();
                    let tf = group.frequencies(0, keys.len() as u32)?;
                    for (key, &freq) in keys.into_iter().zip(tf) {
                        let (page, off) = location(key)?;
                        let before =
                            chunk.docs_before(page as u8)?.ok_or_else(|| invalid("Field posting has no document."))?;
                        let row = &chunk.rows()[pages_before(chunk.pages(), page)];
                        let rank = crate::walk_verify::doc_rank(chunk.rank_base - base, before, row, off) as usize;
                        let slot = want.get_mut(rank).ok_or_else(|| invalid("Field rank outside document map."))?;
                        *slot = slot.saturating_add(u16::from(freq));
                    }
                }
            }
            let mut rank = 0;
            for index in start..end {
                let sb = docs.meta().dir[index].sb;
                let mut chunk = docs.docs_from(sb)?.ok_or_else(|| invalid("Missing field superblock."))?;
                for (i, page) in pages_of(*chunk.pages()).enumerate() {
                    let mask = chunk.rows()[i];
                    let pg = page % SIFT_BLK_PAGES;
                    let lengths = chunk.field_lengths(field, page / SIFT_BLK_PAGES, 1 << pg)?;
                    let row = lengths.row(pg).ok_or_else(|| invalid("Missing field length row."))?;
                    for off in rows_of(&mask) {
                        let n = row[off];
                        if want[rank] != n {
                            return Err(invalid(format!("Length of field {field} differs from its term frequencies.")));
                        }
                        sum += u64::from(n);
                        nonzero += u64::from(n != 0);
                        rank += 1;
                    }
                }
            }
            start = end;
        }
        if sum != expected || nonzero != totals.ndocs_nonzero[field] {
            return Err(invalid("Field totals differ from stored lengths."));
        }
    }
    Ok(())
}
