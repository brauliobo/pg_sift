//! Synthetic equivalence + microbenchmark tests for Track 7C (`InvDriver` and `WbufReaderDriver`).

use std::collections::BTreeMap;
use std::time::Instant;

use sift_abi::varint::put_varint;
use sift_bm25::inv_buf::InvTermInput;
use sift_bm25::inv_driver::{InvDriver, InvHost};
use sift_bm25::wbuf_asm::{WbufPageHost, WbufReaderDriver};
use sift_bm25::wbuf_read::{WbufPackTerm, wbuf_pack_piece_into};
use sift_host::SiftError;

fn hash32(bytes: &[u8]) -> u32 {
    let mut h: u32 = 2_166_136_261;
    for &b in bytes {
        h ^= u32::from(b);
        h = h.wrapping_mul(16_777_619);
    }
    h
}

fn encode_pos_payload(positions: &[u32]) -> Vec<u8> {
    let mut out = Vec::new();
    if positions.is_empty() {
        return out;
    }
    if positions.len() == 1 {
        put_varint(&mut out, u64::from(positions[0]) << 1);
    } else {
        put_varint(&mut out, (u64::from(positions[0]) << 1) | 1);
        put_varint(&mut out, (positions.len() - 2) as u64);
        let mut prev = positions[0];
        for &p in &positions[1..] {
            put_varint(&mut out, u64::from(p - prev - 1));
            prev = p;
        }
    }
    out
}

struct CaptureInvHost {
    docs_seen: usize,
    cur_term: Vec<u8>,
    cur_haspos: bool,
    cur_postings: Vec<(u64, u8, u16, Vec<u8>)>,
    terms: BTreeMap<Vec<u8>, (bool, Vec<(u64, u8, u16, Vec<u8>)>)>,
}

impl CaptureInvHost {
    fn new() -> Self {
        Self {
            docs_seen: 0,
            cur_term: Vec::new(),
            cur_haspos: false,
            cur_postings: Vec::new(),
            terms: BTreeMap::new(),
        }
    }
}

impl InvHost for CaptureInvHost {
    fn check_reserve(&mut self, _: usize, _: usize, _: usize) -> Result<(), SiftError> {
        Ok(())
    }
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
    fn segw_add_docs(
        &mut self,
        keys: &[u64],
        _: &[u16],
        _: Option<&[u16]>,
        _: Option<&[i64]>,
        _: Option<&[u8]>,
    ) -> Result<(), SiftError> {
        self.docs_seen += keys.len();
        Ok(())
    }
    fn segw_begin_term(&mut self, term: &[u8], haspos: bool) -> Result<(), SiftError> {
        self.cur_term.clear();
        self.cur_term.extend_from_slice(term);
        self.cur_haspos = haspos;
        self.cur_postings.clear();
        Ok(())
    }
    fn segw_put_postings(
        &mut self,
        keys: &[u64],
        tf: &[u8],
        dl: &[u16],
        pos: &[u8],
        plen: &[u32],
        haspos: bool,
    ) -> Result<(), SiftError> {
        let mut off = 0usize;
        for i in 0..keys.len() {
            let pbytes = if haspos {
                let len = plen[i] as usize;
                let s = pos[off..off + len].to_vec();
                off += len;
                s
            } else {
                Vec::new()
            };
            self.cur_postings.push((keys[i], tf[i], dl[i], pbytes));
        }
        Ok(())
    }
    fn segw_end_term(&mut self) -> Result<(), SiftError> {
        let term = core::mem::take(&mut self.cur_term);
        let postings = core::mem::take(&mut self.cur_postings);
        self.terms.insert(term, (self.cur_haspos, postings));
        Ok(())
    }
    fn run_sample(&mut self, _: &[u8]) -> Result<(), SiftError> {
        Ok(())
    }
    fn run_put(&mut self, _: &[u8]) -> Result<(), SiftError> {
        Ok(())
    }
}

#[test]
fn inv_driver_promote_equivalence_and_bench() {
    const NDOCS: usize = 2_000;
    const TERMS_PER_DOC: usize = 40;
    const VOCAB_SIZE: usize = 1_200;

    let vocab: Vec<(Vec<u8>, u32)> = (0..VOCAB_SIZE)
        .map(|i| {
            let s = format!("k_{i:04}").into_bytes();
            let h = hash32(&s);
            (s, h)
        })
        .collect();

    struct SynthDoc {
        key: u64,
        dl: u32,
        entries: Vec<(usize, u8, Vec<u8>)>,
    }

    let mut docs = Vec::with_capacity(NDOCS);
    let mut reference: BTreeMap<Vec<u8>, Vec<(u64, u8, u16, Vec<u8>)>> = BTreeMap::new();
    let mut rng: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next_u64 = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };

    for d in 0..NDOCS {
        let key = ((d as u64 + 1) << 16) | 1;
        let mut chosen = Vec::with_capacity(TERMS_PER_DOC);
        let mut seen = std::collections::HashSet::with_capacity(TERMS_PER_DOC * 2);
        let mut dl = 0u32;
        while chosen.len() < TERMS_PER_DOC {
            let tid = (next_u64() as usize) % VOCAB_SIZE;
            if !seen.insert(tid) {
                continue;
            }
            let tf = ((next_u64() % 4) + 1) as u8;
            let base_pos = (chosen.len() as u32) * 5;
            let positions: Vec<u32> = (0..u32::from(tf)).map(|j| base_pos + j * 2).collect();
            let pos_bytes = encode_pos_payload(&positions);
            dl += u32::from(tf);
            chosen.push((tid, tf, pos_bytes));
        }
        let dl16 = dl.min(u32::from(u16::MAX)) as u16;
        for &(tid, tf, ref pos_bytes) in &chosen {
            reference.entry(vocab[tid].0.clone()).or_default().push((
                key,
                tf,
                dl16,
                pos_bytes.clone(),
            ));
        }
        docs.push(SynthDoc {
            key,
            dl,
            entries: chosen,
        });
    }

    let mut ib = InvDriver::new(64 << 20, true, 1_000_000, 1 << 28, 60_000);
    let mut host = CaptureInvHost::new();
    let mut inputs: Vec<InvTermInput<'_>> = Vec::with_capacity(TERMS_PER_DOC);

    let t0 = Instant::now();
    for doc in &docs {
        inputs.clear();
        for &(tid, tf, ref pos_bytes) in &doc.entries {
            inputs.push(InvTermInput {
                term: &vocab[tid].0,
                hash: vocab[tid].1,
                tf,
                pos: Some(pos_bytes.as_slice()),
                r#ref: 0,
            });
        }
        ib.resolve_only(&mut inputs);
        ib.add_attrs(
            &mut host,
            doc.key,
            &mut inputs,
            doc.dl,
            &[],
            0,
            60_000,
            1_000_000,
            1 << 30,
        )
        .unwrap();
    }
    let elapsed = t0.elapsed();
    let ns_per_doc = elapsed.as_nanos() as f64 / NDOCS as f64;
    eprintln!(
        "[bench] inv_driver_promote ({NDOCS} docs x {TERMS_PER_DOC} terms + pos): {:.2} ms ({ns_per_doc:.0} ns/doc)",
        elapsed.as_secs_f64() * 1000.0
    );

    ib.write_segment(&mut host).unwrap();
    assert_eq!(host.docs_seen, NDOCS);
    assert_eq!(host.terms.len(), reference.len());
    for (term, ref_postings) in &reference {
        let (haspos, got_postings) = host.terms.get(term).expect("missing term");
        assert!(*haspos);
        assert_eq!(got_postings, ref_postings);
    }
}

struct SliceWbufHost {
    pages: Vec<(Vec<u8>, u16)>,
    cur: Option<usize>,
}

impl SliceWbufHost {
    fn new(pages: Vec<(Vec<u8>, u16)>) -> Self {
        Self { pages, cur: None }
    }
}

impl WbufPageHost for SliceWbufHost {
    fn next_page(&mut self, _force: bool) -> Result<Option<(usize, u16, bool)>, SiftError> {
        let next = match self.cur {
            None => 0,
            Some(i) => i + 1,
        };
        if next >= self.pages.len() {
            return Ok(None);
        }
        self.cur = Some(next);
        let len = self.pages[next].0.len();
        let flags = self.pages[next].1;
        let has_next = next + 1 < self.pages.len();
        Ok(Some((len, flags, has_next)))
    }
    fn page_recs(&self) -> &[u8] {
        &self.pages[self.cur.unwrap()].0
    }
}

#[test]
fn wbuf_reader_driver_pos_parity_and_bench() {
    const NDOCS: usize = 1_000;
    const TERMS_PER_DOC: usize = 30;
    const PAGE_CAP: usize = 7_000;

    let vocab: Vec<(Vec<u8>, u32)> = (0..500)
        .map(|i| {
            let s = format!("t_{i:04}").into_bytes();
            let h = hash32(&s);
            (s, h)
        })
        .collect();

    let mut pages: Vec<(Vec<u8>, u16)> = Vec::new();
    let mut cur_page: Vec<u8> = Vec::with_capacity(PAGE_CAP);
    let mut bloom = [0u64; 4];
    let mut scratch = vec![0u8; 4096];

    for d in 0..NDOCS {
        let tid = [0u16, (d / 100) as u16 + 1, (d % 100) as u16 + 1];
        let mut pos_bufs: Vec<Vec<u8>> = Vec::with_capacity(TERMS_PER_DOC);
        let mut terms: Vec<WbufPackTerm<'_>> = Vec::with_capacity(TERMS_PER_DOC);
        let mut termbytes = 0usize;
        let mut dl = 0u16;
        for j in 0..TERMS_PER_DOC {
            let tidx = (d * 13 + j * 7) % vocab.len();
            let tf = ((j % 3) + 1) as u8;
            let positions: Vec<u32> = (0..u32::from(tf)).map(|k| (j as u32) * 4 + k).collect();
            pos_bufs.push(encode_pos_payload(&positions));
            termbytes += vocab[tidx].0.len();
            dl += u16::from(tf);
        }
        let mut pos_bytes = 0u32;
        for (j, pb) in pos_bufs.iter().enumerate() {
            let tidx = (d * 13 + j * 7) % vocab.len();
            let tf = ((j % 3) + 1) as u8;
            pos_bytes += pb.len() as u32;
            terms.push(WbufPackTerm {
                hash: vocab[tidx].1,
                tf,
                term: &vocab[tidx].0,
                pos: pb.as_slice(),
            });
        }
        let used = wbuf_pack_piece_into(
            &mut scratch,
            tid,
            dl,
            &[],
            false,
            &terms,
            termbytes,
            true,
            pos_bytes,
            false,
            &mut bloom,
        );
        // Mark 10% of docs deleted via SIFT_WBUF_DELETED (0x0001) in flags at offset 6.
        if d % 10 == 0 {
            let flags = u16::from_le_bytes([scratch[6], scratch[7]]) | 0x0001;
            scratch[6..8].copy_from_slice(&flags.to_le_bytes());
        }
        if cur_page.len() + used > PAGE_CAP && !cur_page.is_empty() {
            pages.push((core::mem::take(&mut cur_page), 0));
        }
        cur_page.extend_from_slice(&scratch[..used]);
    }
    if !cur_page.is_empty() {
        pages.push((cur_page, 0));
    }

    type DocSummary = (
        [u8; 6],
        u16,
        u8,
        bool,
        bool,
        u32,
        usize,
        usize,
        usize,
        usize,
        usize,
    );

    let run_scan = |need_pos: bool| -> (Vec<DocSummary>, usize, usize, u64, std::time::Duration) {
        let mut host = SliceWbufHost::new(pages.clone());
        let mut drv = WbufReaderDriver::with_need_pos(1, need_pos);
        let mut summaries = Vec::with_capacity(NDOCS);
        let mut deleted_count = 0usize;
        let mut pos_docs = 0usize;
        let mut sum_dl = 0u64;
        let t0 = Instant::now();
        while let Some(doc) = drv.next_doc(&mut host).unwrap() {
            if doc.deleted {
                deleted_count += 1;
            }
            if doc.has_pos {
                pos_docs += 1;
            }
            sum_dl += u64::from(doc.dl);
            assert_eq!(doc.nterms, TERMS_PER_DOC as u32);
            summaries.push((
                doc.tid_bytes,
                doc.dl,
                doc.nfields,
                doc.deleted,
                doc.assembled,
                doc.nterms,
                doc.fdl_off,
                doc.hash_off,
                doc.tf_off,
                doc.len_off,
                doc.terms_off,
            ));
        }
        (summaries, deleted_count, pos_docs, sum_dl, t0.elapsed())
    };

    let (sum_pos, del_pos, pos_cnt_true, dl_pos, dur_pos) = run_scan(true);
    let (sum_nopos, del_nopos, pos_cnt_false, dl_nopos, dur_nopos) = run_scan(false);

    assert_eq!(sum_pos.len(), NDOCS);
    assert_eq!(del_pos, NDOCS / 10);
    assert_eq!(pos_cnt_true, NDOCS - NDOCS / 10);
    assert_eq!(pos_cnt_false, 0);
    assert_eq!(sum_pos, sum_nopos);
    assert_eq!(del_pos, del_nopos);
    assert_eq!(dl_pos, dl_nopos);
    eprintln!(
        "[bench] wbuf_reader_driver need_pos=true  ({NDOCS} docs x {TERMS_PER_DOC} terms, 10% del): {:.2} ms ({:.0} ns/doc)",
        dur_pos.as_secs_f64() * 1000.0,
        dur_pos.as_nanos() as f64 / NDOCS as f64
    );
    eprintln!(
        "[bench] wbuf_reader_driver need_pos=false ({NDOCS} docs x {TERMS_PER_DOC} terms, 10% del): {:.2} ms ({:.0} ns/doc)",
        dur_nopos.as_secs_f64() * 1000.0,
        dur_nopos.as_nanos() as f64 / NDOCS as f64
    );
}
