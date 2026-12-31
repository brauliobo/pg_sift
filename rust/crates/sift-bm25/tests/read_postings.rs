mod written;

use sift_bm25::dict::SIFT_TERM_POS;
use sift_bm25::dict::block::DecodedTermMeta;
use sift_bm25::read::{Postings, TermInfo};
use sift_host::SiftError;
use written::{Memory, PositionForm, Term, random_term, read_term, write_term};

fn without_positions(term: &Term) -> Term {
    term.iter().map(|(&key, &(frequency, _))| (key, (frequency, Vec::new()))).collect()
}

fn written(term: &Term, fmt11: bool, positions: Option<PositionForm>) -> (Vec<u8>, TermInfo) {
    let mut out = Memory::new(vec![0; 64]);
    let info = write_term(&mut out, term, fmt11, positions);
    (out.0, info)
}

fn read(bytes: &[u8], info: &TermInfo, step: u32) -> Result<Term, SiftError> {
    read_term(Postings::new(bytes, info.clone())?, info.meta.flags & SIFT_TERM_POS != 0, step)
}

const SHAPES: [(usize, u64, u64, u64); 9] = [
    (1, 9, 5, 3),
    (2, 90_000, 5, 200),
    (40, 90_000, 60, 1),
    (90, 90_000, 60, 30),
    (900, 4_000_000, 291, 255),
    (20_000, 40_000_000, 30, 40),
    (9000, 3000, 30, 3),
    (60_000, 1500, 60, 250),
    (60_000, 1500, 60, 1),
];

const FORMS: [(bool, Option<PositionForm>); 6] = [
    (false, None),
    (true, None),
    (false, Some((false, false))),
    (false, Some((true, false))),
    (true, Some((false, true))),
    (true, Some((true, true))),
];

#[test]
fn documents_frequencies_and_positions_come_back_in_every_form() {
    let mut forms = std::collections::BTreeSet::new();
    for (seed, &(count, blocks, offsets, most)) in SHAPES.iter().enumerate() {
        let term = random_term(seed as u64 + 1, count, blocks, offsets, most);
        let bare = without_positions(&term);
        for (fmt11, positions) in FORMS {
            let (bytes, info) = written(&term, fmt11, positions);
            forms.insert(info.meta.flags);
            let context = format!("{count} {blocks} {offsets} {most} {fmt11} flags {:#x}", info.meta.flags);
            let expected = if positions.is_some() { &term } else { &bare };
            assert!(read(&bytes, &info, 1).unwrap() == *expected, "{context}");
            let skipped = read(&bytes, &info, 3).unwrap();
            assert!(skipped.iter().all(|(key, document)| expected.get(key) == Some(document)), "{context}");
        }
    }
    assert!(forms.len() >= 20, "{forms:?}");
}

#[test]
fn a_seek_backwards_stays_and_the_end_is_final() {
    let term = random_term(3, 900, 90_000, 60, 9);
    let (bytes, info) = written(&term, true, None);
    let mut postings = Postings::new(&bytes[..], info).unwrap();
    let sb = postings.seek(100).unwrap().unwrap().documents().sb;
    assert_eq!(postings.seek(0).unwrap().unwrap().documents().sb, sb);
    assert!(postings.seek(u32::MAX).unwrap().is_none());
    assert!(postings.seek(0).unwrap().is_none());
}

#[test]
fn damaged_postings_never_panic() {
    let mut refused = 0;
    for (count, blocks, step) in [(60, 90_000, 3), (900, 4_000_000, 61), (9000, 3000, 601)] {
        let term = random_term(5, count, blocks, 60, 40);
        for (fmt11, positions) in FORMS {
            let (bytes, info) = written(&term, fmt11, positions);
            let meta = info.meta;
            for at in (meta.post_off as usize..bytes.len()).step_by(step) {
                for damage in [0xFF, 0x80, 0x01] {
                    let mut bad = bytes.clone();
                    bad[at] ^= damage;
                    refused += u32::from(read(&bad, &info, 1).is_err());
                }
            }
            for bad in [
                DecodedTermMeta { df: meta.df + 1, ..meta },
                DecodedTermMeta { codec_len: meta.codec_len + 9, ..meta },
                DecodedTermMeta { nnib: meta.nnib / 2, ..meta },
                DecodedTermMeta { post_len: u64::MAX, ..meta },
                DecodedTermMeta { pos_len: meta.pos_len / 2, ..meta },
                DecodedTermMeta { pos_len: 1, ..meta },
                DecodedTermMeta { flags: meta.flags ^ 1, ..meta },
                DecodedTermMeta { flags: meta.flags ^ SIFT_TERM_POS, ..meta },
            ] {
                let _ = read(&bytes, &TermInfo { meta: bad, inline_positions: info.inline_positions.clone() }, 1);
            }
        }
    }
    assert!(refused > 100, "{refused}");
}
