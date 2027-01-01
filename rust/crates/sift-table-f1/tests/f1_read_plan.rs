use sift_f1_store::dml_scan_reader_abi_types::{CSiftTblScanSeg, CSiftWbufSpan};
use sift_table_f1::read_plan::{
    WideDict, analyze_plan, analyze_thin_mask, exact_share, find_exception, offmask_count, offmask_subtract, wbuf_has,
    wbuf_window,
};

fn seg(vbase: u64, vcap: u16) -> CSiftTblScanSeg {
    CSiftTblScanSeg { vbase, vcap, ..Default::default() }
}

#[test]
fn analyze_samples_the_gaps_between_write_buffers() {
    let plan = analyze_plan(&[seg(0, 32), seg(64, 32)], 200, 1_200_000, 100);
    assert_eq!(plan.ranges, [[32, 64], [96, 200]]);
    assert_eq!((plan.total, plan.keep), (136, 10));
    assert!(analyze_plan(&[seg(0, 32)], 32, 0, 100).ranges.is_empty());
}

#[test]
fn thin_mask_keeps_every_row_at_one_and_a_share_above() {
    let mut mask = [u64::MAX; 8];
    analyze_thin_mask(7, 1, 291, &mut mask[..5]);
    assert_eq!(offmask_count(&mask[..5]), 291);
    analyze_thin_mask(7, 10, 291, &mut mask[..5]);
    assert!((10..60).contains(&offmask_count(&mask[..5])));
    assert_eq!(mask[5..], [u64::MAX; 3]);
}

#[test]
fn subtracting_deleted_rows_counts_the_rest() {
    let mut mask = [0b1111, 0b11];
    assert_eq!(offmask_subtract(&mut mask, &[0b0101, 0b10]), 3);
    assert_eq!(mask, [0b1010, 0b01]);
}

#[test]
fn exceptions_end_at_a_truncated_image() {
    let image =
        |attno: u16, bytes: &[u8]| [&attno.to_ne_bytes()[..], &(bytes.len() as u32).to_ne_bytes()[..], bytes].concat();
    let row = [image(2, b"ab"), image(5, b""), image(9, b"xyz")].concat();
    for (attno, found) in [(2, Some(&b"ab"[..])), (5, Some(&b""[..])), (9, Some(&b"xyz"[..])), (3, None)] {
        assert_eq!(find_exception(&row, attno), found, "attno {attno}");
    }
    for end in [0, 5, 7, row.len() - 1] {
        assert_eq!(find_exception(&row[..end], 9), None, "end {end}");
    }
}

#[test]
fn windows_stop_at_write_buffers() {
    let span = |vbase, count| CSiftWbufSpan { vbase, count, _pad: 0 };
    let spans = [span(0, 0), span(64, 40), span(320, 1)];
    for (sb, end, has) in [(0, 2, false), (2, 3, true), (3, 4, true), (4, 10, false), (10, 11, true), (11, 50, false)] {
        assert_eq!((wbuf_window(&spans, sb, 50, 32), wbuf_has(&spans, sb, 32)), (end, has), "sb {sb}");
    }
    assert_eq!(exact_share([32, 33].into_iter(), 0.0, 10.0, 32), 0.7);
    assert_eq!(exact_share([320].into_iter(), 5.0, 5.0, 32), 0.0);
}

#[test]
fn wide_dictionary_reuses_codes_and_stops_at_its_limit() {
    let mut dict = WideDict::new(24, 100);
    let codes = [&b"abc"[..], b"", b"abc", b"12345678"].map(|v| dict.intern(v, "c").unwrap());
    assert_eq!(codes, [0, 1, 0, 2]);
    assert_eq!((dict.len(), dict.offsets(), dict.bytes().len()), (3, &[0, 8, 16, 24][..], 24));
    assert!(dict.intern(b"more", "c").is_err());
    assert_eq!(dict.intern(b"abc", "c").unwrap(), 0);
}

#[test]
fn earliest_ready_part_wins_ties() {
    use sift_table_f1::core_gscan_engine::reader_pick_min_sb_part;
    for parts in [vec![], vec![None], vec![None, Some(9), Some(0), Some(0)], vec![Some(u32::MAX), None]] {
        let expected = parts.iter().flatten().min().and_then(|sb| parts.iter().position(|p| p.as_ref() == Some(sb)));
        assert_eq!(reader_pick_min_sb_part(parts.into_iter()), expected);
    }
}
#[test]
fn page_filter_visits_only_selected_offsets_and_propagates_errors() {
    use sift_table_f1::read_plan::filter_offsets;
    let mut mask = [0u64; sift_abi::format::SIFT_OFFMASK_WORDS];
    mask[0] = 1 | (1 << 63);
    mask[1] = 3;
    let mut seen = Vec::new();
    let left = filter_offsets(&mut mask, |off| {
        seen.push(off);
        Ok::<_, ()>(off % 2 == 0)
    });
    assert_eq!(seen, [1, 64, 65, 66]);
    assert_eq!(left, Ok(2));
    assert_eq!(&mask[..2], &[1 << 63, 2]);
    assert_eq!(filter_offsets(&mut mask, |off| Err(off)), Err(64));
}
