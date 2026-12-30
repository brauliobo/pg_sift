use sift_f2_manifest::col_delta::{SiftColDeltaEntryHdr, visit_records};

#[test]
fn bounds_each_entry_before_visiting() {
    let mut data = [0; 112];
    for len in 0..=49 {
        SiftColDeltaEntryHdr {
            rec_bytes: len,
            ..Default::default()
        }
        .encode(&mut data[64..]);
        let mut visited = false;
        let result = visit_records(&data, 0, 112, |_, _, _| {
            visited = true;
            Ok(false)
        });
        assert_eq!(visited, (32..=48).contains(&len));
        assert_eq!(result.is_ok(), visited);
    }
    for end in 65..96 {
        assert!(visit_records(&data, 0, end, |_, _, _| Ok(true)).is_err());
    }
}

#[test]
fn resume_and_stop_at_record_boundaries() {
    let mut data = [0; 144];
    for (at, len) in [(64, 48), (112, 32)] {
        SiftColDeltaEntryHdr {
            rec_bytes: len,
            ..Default::default()
        }
        .encode(&mut data[at..]);
    }
    for (start, stop, expected) in [
        (0, false, vec![(64, 48), (112, 32)]),
        (112, false, vec![(112, 32)]),
        (0, true, vec![(64, 48)]),
        (144, false, vec![]),
    ] {
        let mut seen = Vec::new();
        visit_records(&data, start, 144, |at, bytes, h| {
            assert_eq!(bytes.len(), usize::from(h.rec_bytes));
            seen.push((at, bytes.len()));
            Ok(!stop)
        })
        .unwrap();
        assert_eq!(seen, expected);
    }
}
