use sift_abi::engine::CSiftSegEntry;
use sift_abi::ffi::{CSiftExtent, CSiftSectionRef};
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_bm25::segment::header::SegmentHeader;
use sift_f1_store::wire::SIFT_MAX_EXTENTS;

const STREAM: u64 = 8000;

fn header() -> SegmentHeader {
    SegmentHeader {
        generation: 7,
        ndocs: 3,
        sum_dl: 30,
        nterms: 5,
        avgdl_ref: 10.0,
        sb_lo: 1,
        sb_hi: 2,
        live_first: 9,
        live_npages: 1,
        dict_root_len: 2,
        dict_root_off: 400,
        docmap: CSiftSectionRef { off: 0, len: 100 },
        postings: CSiftSectionRef { off: 100, len: 200 },
        dict: CSiftSectionRef { off: 300, len: 100 },
        dict_index: CSiftSectionRef { off: 400, len: 16 },
        extents: vec![CSiftExtent { start: 4, nblocks: 1 }, CSiftExtent { start: 8, nblocks: 3 }],
    }
}

fn entry() -> CSiftSegEntry {
    CSiftSegEntry {
        generation: 7,
        kind: SIFT_SEG_IMMUTABLE,
        format: 1,
        sb_lo: 1,
        sb_hi: 2,
        ndocs: 3,
        sum_dl: 30,
        ..Default::default()
    }
}

#[test]
fn a_header_survives_encoding_and_ignores_the_bytes_of_the_owner() {
    let mut bytes = header().encode().unwrap();
    assert_eq!(bytes.len(), 132 + 16);
    assert_eq!(bytes[56..64], 400u64.to_le_bytes());
    assert_eq!(bytes[80..88], 100u64.to_le_bytes());
    assert_eq!(bytes[128..132], 2u32.to_le_bytes());
    bytes.extend([1, 2, 3]);
    assert_eq!(SegmentHeader::decode(4, &bytes).unwrap(), header());
}

#[test]
fn a_short_page_or_too_many_extents_are_refused() {
    let bytes = header().encode().unwrap();
    for len in [0, 131, 132, 147] {
        let found = SegmentHeader::decode(4, &bytes[..len]).unwrap_err();
        assert!(format!("{found:?}").contains(&format!("Header block 4 holds {len} bytes.")), "{found:?}");
    }
    let full = |n| SegmentHeader { extents: vec![CSiftExtent { start: 1, nblocks: 1 }; n], ..header() }.encode();
    assert!(full(SIFT_MAX_EXTENTS).is_ok());
    assert!(full(SIFT_MAX_EXTENTS + 1).is_err());
}

#[test]
fn a_header_must_fit_its_entry_and_its_stream() {
    header().check(&entry(), STREAM).unwrap();
    let refused = |header: &SegmentHeader, entry: &CSiftSegEntry, reason: &str| {
        let found = format!("{:?}", header.check(entry, STREAM).unwrap_err());
        assert!(found.contains(reason), "{found}");
    };
    refused(&header(), &CSiftSegEntry { kind: 2, ..entry() }, "The segment is not immutable.");
    refused(&header(), &CSiftSegEntry { format: 12, ..entry() }, "Segment format 12 is newer than 11.");
    let of_the_header: [fn(&mut SegmentHeader); 7] = [
        |h| h.generation = 8,
        |h| h.ndocs = 0,
        |h| h.sum_dl = 1,
        |h| h.sb_hi = 0,
        |h| h.avgdl_ref = 0.0,
        |h| h.avgdl_ref = f32::NAN,
        |h| h.live_npages = 0,
    ];
    let of_the_sections: [fn(&mut SegmentHeader); 5] = [
        |h| h.docmap.len = 3,
        |h| h.postings.off = 99,
        |h| h.postings.len = u64::MAX,
        |h| h.dict_root_off = STREAM - 15,
        |h| h.dict_root_off = u64::MAX,
    ];
    for (damages, reason) in
        [(&of_the_header[..], "Header: gen"), (&of_the_sections[..], "Sections do not tile the stream.")]
    {
        for damage in damages {
            let mut damaged = header();
            damage(&mut damaged);
            refused(&damaged, &entry(), reason);
        }
    }
}
