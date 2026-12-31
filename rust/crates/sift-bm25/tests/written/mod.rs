use std::collections::BTreeMap;

use sift_abi::varint::put_varint;
use sift_bm25::dict::block::DecodedTermMeta;
use sift_bm25::posting::postw_driver::{EmittedTermMeta, PostwDriver, PostwHost, SpoolSlot};
use sift_bm25::read::{Postings, TermInfo};
use sift_host::SiftError;
use sift_page::ByteSource;

/// The posting writer of today, writing to memory.
pub struct Memory(pub Vec<u8>, Vec<u8>);

impl Memory {
    pub fn new(before: Vec<u8>) -> Self {
        Self(before, Vec::new())
    }
}

#[rustfmt::skip]
impl PostwHost for Memory {
    fn blob_max(&self, _: bool) -> u64 { 1 << 30 }
    fn check_interrupts(&mut self) -> Result<(), SiftError> { Ok(()) }
    fn sw_tell(&self) -> u64 { self.0.len() as u64 }
    fn sw_write(&mut self, data: &[u8]) -> Result<(), SiftError> { self.0.extend_from_slice(data); Ok(()) }
    fn sw_write_spool(&mut self, _: SpoolSlot) -> Result<(), SiftError> { unreachable!() }
    fn sw_write_spool32(&mut self, _: SpoolSlot) -> Result<(), SiftError> { unreachable!() }
    fn spool_init(&mut self, _: usize, _: usize, _: bool, _: bool, _: bool, _: usize) -> Result<(), SiftError> { Ok(()) }
    fn spool_open_slot(&mut self, _: SpoolSlot) -> Result<(), SiftError> { unreachable!() }
    fn spool_write(&mut self, _: SpoolSlot, _: &[u8]) -> Result<(), SiftError> { unreachable!() }
    fn spool_close(&mut self, _: SpoolSlot) {}
    fn spool_finish_cleanup(&mut self) {}
    fn ks_add(&mut self, _: &[u64]) -> Result<(), SiftError> { unreachable!() }
    fn ks_spilled(&self) -> bool { false }
    fn ks_spool_gate(&mut self) -> Result<(), SiftError> { unreachable!() }
    fn ks_read_begin(&mut self) -> Result<(), SiftError> { unreachable!() }
    fn ks_read_group(&mut self, _: &mut [u64]) -> Result<usize, SiftError> { unreachable!() }
    fn ks_encode_list(&mut self, _: bool, _: bool, _: bool) -> Result<u64, SiftError> { unreachable!() }
    fn ks_close(&mut self) {}
    fn rawfile_reset_write(&mut self, _: &[u8]) -> Result<(), SiftError> { unreachable!() }
    fn rawfile_write(&mut self, _: &[u8]) -> Result<(), SiftError> { unreachable!() }
    fn rawfile_stream_to_pos(&mut self, _: usize, _: u32) -> Result<usize, SiftError> { unreachable!() }
    fn rawfile_close(&mut self) {}
    fn on_header(&mut self, _: &mut EmittedTermMeta, inline: Option<&[u8]>) -> Result<bool, SiftError> {
        self.1 = inline.unwrap_or_default().to_vec();
        Ok(false)
    }
    fn read_pos_source(&mut self, _: &mut [u8]) -> Result<usize, SiftError> { unreachable!() }
}

/// The documents of a term, how often it is in each, and where.
pub type Term = BTreeMap<u64, (u8, Vec<u32>)>;

/// How positions are stored: in packed blocks, with wide checkpoints.
pub type PositionForm = (bool, bool);

pub fn random_term(seed: u64, count: usize, blocks: u64, offsets: u64, most: u64) -> Term {
    let mut state = seed * 2 + 1;
    let mut below = |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % n
    };
    let mut document = |_| {
        let (key, frequency) = (below(blocks) << 16 | (below(offsets) + 1), below(most) as u8 + 1);
        let mut last = below(3000) as u32;
        let mut positions = vec![last];
        positions.extend((0..below(4)).map(|_| {
            last += below(500) as u32 + 1;
            last
        }));
        (key, (frequency, positions))
    };
    (0..count).map(&mut document).collect()
}

pub fn position_records(term: &Term) -> (Vec<u8>, Vec<u32>) {
    let (mut records, mut lengths) = (Vec::new(), Vec::new());
    for (_, positions) in term.values() {
        let start = records.len();
        put_varint(&mut records, u64::from(positions[0]) << 1 | u64::from(positions.len() > 1));
        if positions.len() > 1 {
            put_varint(&mut records, positions.len() as u64 - 2);
            positions.windows(2).for_each(|pair| put_varint(&mut records, u64::from(pair[1] - pair[0] - 1)));
        }
        lengths.push((records.len() - start) as u32);
    }
    (records, lengths)
}

/// Appends the postings of `term` to `out`.
pub fn write_term(out: &mut Memory, term: &Term, fmt11: bool, positions: Option<PositionForm>) -> TermInfo {
    let mut writer = PostwDriver::new(true, 1.2, 0.75, 10.0, [0.0; 14], 8192);
    writer.fmt11 = fmt11;
    (writer.posblk, writer.fmt64) = positions.unwrap_or_default();
    let (records, lengths) = position_records(term);
    let (records, lengths) = (positions.map(|_| &records[..]), positions.map(|_| &lengths[..]));
    let keys = term.keys().copied().collect::<Vec<_>>();
    let tf = term.values().map(|&(frequency, _)| frequency).collect::<Vec<_>>();
    writer.add(out, &keys, &tf, &vec![12; keys.len()], records, lengths).unwrap();
    let meta = writer.end_term(out).unwrap();
    let EmittedTermMeta {
        df,
        post_off,
        post_len,
        codec_len,
        nnib,
        pos_len,
        inline_keys,
        inline_tf,
        flags,
        max_bound,
        ..
    } = meta;
    let meta = DecodedTermMeta {
        df,
        post_off,
        post_len,
        codec_len,
        nnib,
        pos_len,
        inline_pos_off: None,
        inline_keys,
        inline_tf,
        flags,
        max_bound,
    };
    TermInfo { meta, inline_positions: core::mem::take(&mut out.1) }
}

/// Reads the group at every `step`th superblock.
pub fn read_term<B: ByteSource>(mut postings: Postings<B>, stored: bool, step: u32) -> Result<Term, SiftError> {
    let (mut found, mut from) = (Term::new(), 0);
    while let Some(mut group) = postings.seek(from)? {
        let documents = group.documents();
        let (sb, count) = (documents.sb, documents.count);
        let pages = (0..256u64).filter(|p| documents.pages[*p as usize / 64] >> (p % 64) & 1 != 0);
        let mut keys = Vec::new();
        for (page, row) in pages.zip(documents.rows.chunks_exact(documents.width)) {
            let set = (0..row.len() * 8).filter(|o| row[o / 8] >> (o % 8) & 1 != 0);
            keys.extend(set.map(|o| (u64::from(sb) * 256 + page) << 16 | (o as u64 + 1)));
        }
        let all = group.frequencies(0, count)?.to_vec();
        let (first, part) = (count / 3, count - count / 3 - count / 4);
        if group.frequencies(first, part)? != &all[first as usize..(first + part) as usize] {
            return Err(SiftError::invariant("a part of the frequencies differs from the whole"));
        }
        for (document, (key, frequency)) in keys.into_iter().zip(all).enumerate() {
            let positions = if stored { group.positions(document as u32)?.to_vec() } else { Vec::new() };
            found.insert(key, (frequency, positions));
        }
        assert!(group.positions(count).is_err());
        assert!(sb >= from);
        from = sb.saturating_add(step);
    }
    Ok(found)
}
