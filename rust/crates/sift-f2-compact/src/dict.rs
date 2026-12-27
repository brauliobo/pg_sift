//! Sorted string dictionary merging (`dict.c`) and Format 2.4 correlation-row
//! signed delete/update delta capture (`corr_row.{h,c}` + `TRMC` wire codec).

// ---------------------------------------------------------------------------
// Dictionary Merge (`dict.c`)
// ---------------------------------------------------------------------------

/// Returns `true` when `map[i] == i` for every `i` (`sift_compact_code_map_is_identity`).
#[inline]
pub fn is_code_map_identity(map: &[u32]) -> bool {
    map.iter().enumerate().all(|(i, &v)| v as usize == i)
}

// ---------------------------------------------------------------------------
// Correlation-Row Delta Capture (`corr_row.{h,c}` + `TRMC` wire codec)
// ---------------------------------------------------------------------------

/// 8-byte header of one serialized correlation row (`SiftCorrRowHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CorrRowHdr {
    pub nvals: u16,
    pub flags: u16,
    pub str_bytes: u32,
}

const _: () = assert!(core::mem::size_of::<CorrRowHdr>() == 8);

/// 16-byte typed scalar cell inside a correlation row (`SiftCorrVal`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CorrVal {
    pub leaf: u16,
    pub kind: u8,
    pub isnull: u8,
    pub str_len: u32,
    pub val: i64,
}

const _: () = assert!(core::mem::size_of::<CorrVal>() == 16);
