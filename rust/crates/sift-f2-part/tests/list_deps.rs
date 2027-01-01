use sift_f2_part::lookup::list_deps::ListDeps;

const REFS: u16 = 2;
const SUMMARIZED: u16 = 4;

/// Granules 0 and 2 of three depend on the lookup. Granule 0 has the entity 42, the map 77 and one reference.
fn tail(flags: u16) -> Vec<u8> {
    let mut span = Vec::new();
    if flags & SUMMARIZED != 0 {
        for word in [42, 42, 3, 5, 1 | 1 << 32, 42, 77u64] {
            span.extend(word.to_le_bytes());
        }
    }
    span.extend(42i64.to_le_bytes());
    for len in [3, u32::MAX, 1, u32::MAX] {
        span.extend(len.to_le_bytes());
    }
    span.extend(b"keyo");
    let mut tail = vec![0b101, 0, 0, 0, 0, 0, 0, 0];
    for word in [0, span.len() as u32, 0, 0, 0, 0] {
        tail.extend(word.to_le_bytes());
    }
    span.resize(span.len().next_multiple_of(8), 0);
    tail.extend(span);
    tail
}

#[test]
fn reads_lists_with_and_without_a_summary() {
    for flags in [REFS, REFS | SUMMARIZED] {
        let tail = tail(flags);
        let deps = ListDeps::parse(&tail, flags, 3).unwrap();
        assert_eq!([0, 1, 2].map(|g| deps.is_dependent(g)), [Some(true), Some(false), Some(true)]);
        let granule = deps.granule(0).unwrap();
        let refs: Vec<_> = granule.refs(1).map(Result::unwrap).collect();
        assert_eq!((refs.len(), refs[0].fk), (1, 42));
        assert_eq!((refs[0].keys, refs[0].outs), ([Some(&b"key"[..]), None], [Some(&b"o"[..]), None]));
        assert_eq!(granule.summary.is_some(), flags & SUMMARIZED != 0);
        if let Some(summary) = granule.summary {
            assert_eq!((summary.fks().collect(), summary.maps().collect()), (vec![42], vec![77]));
        }
        assert!(deps.granule(1).unwrap().refs(1).next().is_none());
    }
}

#[test]
fn refuses_damaged_lists() {
    let good = tail(REFS | SUMMARIZED);
    for end in 1..good.len() {
        assert!(ListDeps::parse(&good[..end], REFS | SUMMARIZED, 3).is_none(), "{end}");
    }
    for (tail, flags, ngranules) in [(&good[..], 0, 3), (&good, REFS | 1, 3), (&good, REFS, 0), (&[], REFS, 3)] {
        assert!(ListDeps::parse(tail, flags, ngranules).is_none());
    }
    assert_eq!(ListDeps::parse(&[], 0, 3).unwrap().is_dependent(0), None);
    assert_eq!(ListDeps::parse(&good[..8], 0, 3).unwrap().is_dependent(1), Some(false));
    let mut long_list = good.clone();
    long_list[8 + 24 + 32] = 200;
    assert!(ListDeps::parse(&long_list, REFS | SUMMARIZED, 3).unwrap().granule(0).is_none());
}
