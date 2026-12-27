use core::mem::{align_of, offset_of, size_of};

use sift_abi::ffi::{
    CItemPointerData, CSiftAggAcc, CSiftArrayLayout, CSiftColDef, CSiftCompactLineageHdr,
    CSiftGranuleDesc, CSiftGranuleState, CSiftI128, CSiftInterval16, CSiftLookupDepsSlot,
    CSiftManifestScopeRef, CSiftPartEscEntry, CSiftSecDirEntry, CSiftTidIndexEntry,
    CSiftTierPartRef, CSiftTomb, CStringInfoData,
};

#[test]
fn layouts_without_a_probed_c_header_are_pinned() {
    assert_eq!(
        (
            size_of::<CItemPointerData>(),
            align_of::<CItemPointerData>()
        ),
        (6, 2)
    );
    assert_eq!(offset_of!(CStringInfoData, cursor), 16);
    assert_eq!(align_of::<CSiftInterval16>(), 16);
    assert_eq!(align_of::<CSiftI128>(), 16);
    assert_eq!(
        (offset_of!(CSiftTomb, succ), offset_of!(CSiftTomb, seq)),
        (16, 28)
    );
}

#[test]
fn shared_c_abi_mirrors_match_c_layouts() {
    assert_eq!(
        (size_of::<CSiftAggAcc>(), align_of::<CSiftAggAcc>()),
        (32, 8)
    );
    assert_eq!(offset_of!(CSiftAggAcc, aux), 24);

    assert_eq!(
        (
            size_of::<CSiftGranuleDesc>(),
            align_of::<CSiftGranuleDesc>()
        ),
        (64, 8)
    );
    assert_eq!(
        (
            offset_of!(CSiftGranuleDesc, crc32c),
            offset_of!(CSiftGranuleDesc, min_xid),
            offset_of!(CSiftGranuleDesc, row_base)
        ),
        (16, 24, 56)
    );

    assert_eq!(
        (
            size_of::<CSiftLookupDepsSlot>(),
            align_of::<CSiftLookupDepsSlot>()
        ),
        (64, 8)
    );
    assert_eq!(
        (
            offset_of!(CSiftLookupDepsSlot, nfks),
            offset_of!(CSiftLookupDepsSlot, fk_codec),
            offset_of!(CSiftLookupDepsSlot, flags)
        ),
        (32, 56, 60)
    );

    assert_eq!(
        (
            size_of::<CSiftTierPartRef>(),
            align_of::<CSiftTierPartRef>()
        ),
        (96, 8)
    );
    assert_eq!(
        (
            offset_of!(CSiftTierPartRef, obj_hash),
            offset_of!(CSiftTierPartRef, tiered_at),
            offset_of!(CSiftTierPartRef, tail)
        ),
        (32, 56, 72)
    );

    assert_eq!(
        (
            size_of::<CSiftCompactLineageHdr>(),
            align_of::<CSiftCompactLineageHdr>()
        ),
        (56, 8)
    );
    assert_eq!(
        (
            offset_of!(CSiftCompactLineageHdr, pad),
            offset_of!(CSiftCompactLineageHdr, folded_att_bloom),
            offset_of!(CSiftCompactLineageHdr, out_nrows)
        ),
        (28, 32, 48)
    );

    assert_eq!(
        (
            size_of::<CSiftTidIndexEntry>(),
            align_of::<CSiftTidIndexEntry>()
        ),
        (24, 8)
    );
    assert_eq!(offset_of!(CSiftTidIndexEntry, blk_bloom), 16);

    assert_eq!(
        (
            size_of::<CSiftGranuleState>(),
            align_of::<CSiftGranuleState>()
        ),
        (56, 8)
    );
    assert_eq!(
        (
            offset_of!(CSiftGranuleState, dv_gen),
            offset_of!(CSiftGranuleState, ndead),
            offset_of!(CSiftGranuleState, col_count)
        ),
        (8, 40, 52)
    );

    assert_eq!(
        (
            size_of::<CSiftPartEscEntry>(),
            align_of::<CSiftPartEscEntry>()
        ),
        (64, 64)
    );
    assert_eq!(
        (
            offset_of!(CSiftPartEscEntry, part_id),
            offset_of!(CSiftPartEscEntry, mode),
            offset_of!(CSiftPartEscEntry, reserved)
        ),
        (16, 36, 40)
    );

    assert_eq!(
        (
            size_of::<CSiftSecDirEntry>(),
            align_of::<CSiftSecDirEntry>()
        ),
        (24, 8)
    );
    assert_eq!(
        (
            offset_of!(CSiftSecDirEntry, crc32c),
            offset_of!(CSiftSecDirEntry, off),
            offset_of!(CSiftSecDirEntry, len)
        ),
        (4, 8, 16)
    );

    assert_eq!(
        (
            size_of::<CSiftManifestScopeRef>(),
            align_of::<CSiftManifestScopeRef>()
        ),
        (16, 8)
    );
    assert_eq!(
        (
            offset_of!(CSiftManifestScopeRef, header_blk),
            offset_of!(CSiftManifestScopeRef, meta_gen)
        ),
        (4, 8)
    );

    assert_eq!(
        (
            size_of::<CSiftArrayLayout>(),
            align_of::<CSiftArrayLayout>()
        ),
        (32, 8)
    );
    assert_eq!(
        (
            offset_of!(CSiftArrayLayout, block_elem_off),
            offset_of!(CSiftArrayLayout, offsets)
        ),
        (8, 24)
    );
    let empty_layout = CSiftArrayLayout::default();
    assert_eq!((empty_layout.n_parents, empty_layout.n_elems), (0, 0));
    assert!(empty_layout.block_elem_off.is_null());

    assert_eq!(
        (size_of::<CSiftColDef>(), align_of::<CSiftColDef>()),
        (40, 8)
    );
    assert_eq!(
        (
            offset_of!(CSiftColDef, attno),
            offset_of!(CSiftColDef, path),
            offset_of!(CSiftColDef, scale),
            offset_of!(CSiftColDef, name)
        ),
        (8, 16, 24, 32)
    );
    let empty_col = CSiftColDef::default();
    assert_eq!(empty_col.parent, -1);
    assert!(empty_col.path.is_null() && empty_col.name.is_null());
}

#[test]
fn item_pointer_addresses_roundtrip() {
    for (block, offset) in [(0, 1), (0x1234_5678, 0x9ABC), (u32::MAX - 1, u16::MAX)] {
        let tid = CItemPointerData::new(block, offset);
        assert_eq!(
            (tid.block(), tid.ip_posid, tid.is_valid()),
            (block, offset, true)
        );
        assert_eq!(tid.to_u64(), (u64::from(block) << 16) | u64::from(offset));
        assert_eq!(CItemPointerData::from_u64(tid.to_u64()), tid);
    }
    assert!(!CItemPointerData::INVALID.is_valid());
}

#[test]
fn i128_splits_into_low_and_high_words() {
    for v in [0, -1, i128::MIN, i128::MAX, -(1 << 80)] {
        assert_eq!(i128::from(CSiftI128::from(v)), v);
    }
}
