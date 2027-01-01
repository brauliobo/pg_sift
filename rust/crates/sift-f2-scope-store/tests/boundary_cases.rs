use sift_f2_scope_store::chunk_wire::ScopeEmSpan;

#[test]
fn appended_spans_decode_independently() {
    let mut bytes = Vec::new();
    for entries in [0, 1, u32::MAX] {
        let span = ScopeEmSpan {
            raw_off: u64::MAX,
            blob_off: 3,
            cube_base: 5,
            raw_len: 7,
            blob_len: 11,
            encoded_len: 13,
            entries,
        };
        let start = bytes.len();
        span.encode(&mut bytes);
        assert_eq!(bytes.len() - start, ScopeEmSpan::WIRE_SIZE);
        for end in start..bytes.len() {
            assert!(ScopeEmSpan::decode(&bytes[start..end]).is_err());
        }
        assert_eq!(ScopeEmSpan::decode(&bytes[start..]).unwrap(), span);
    }
}

#[test]
fn compact_month_entries_account_for_every_byte_before_fences() {
    use sift_f2_cube::abi_types_io::{SiftScopeEntityMonthEntryC, SiftScopeEntityMonthHeaderC};
    use sift_f2_scope_store::chunk_wire::{decode_em_span, missing_mask_bytes};
    use sift_f2_scope_store::store_common_abi_types::CScopeEmSpan;

    // Two nine-byte cubes. The old writer omitted the intervening mask from the directory.
    let encoded = [1, 2, 18, 1, 2, 18];
    let span = ScopeEmSpan { raw_len: 64, encoded_len: 6, entries: 1, ..Default::default() };
    let entries = decode_em_span(&span, &encoded).unwrap();
    for mask_len in [0, 16] {
        let mut cubes = vec![0u8; 9];
        cubes.resize(9 + mask_len, 1);
        cubes.extend([0; 9]);
        let fences_off = cubes.len().next_multiple_of(8) as u64;
        let entries_off = fences_off + 8;
        let hdr =
            SiftScopeEntityMonthHeaderC { nentries: 2, nfences: 1, fences_off, entries_off, ..Default::default() };
        let dir = CScopeEmSpan { raw_off: entries_off, raw_len: span.raw_len, entries: 1, ..Default::default() };
        let hidden = missing_mask_bytes(
            &[dir],
            || Ok(Some(hdr)),
            |at| {
                let e = &entries[((at - entries_off) / 32) as usize];
                Ok(SiftScopeEntityMonthEntryC { cube_off: e.cube_off, cube_len: e.cube_len, ..Default::default() })
            },
        )
        .unwrap();
        assert_eq!(hidden, mask_len != 0);
    }
}
