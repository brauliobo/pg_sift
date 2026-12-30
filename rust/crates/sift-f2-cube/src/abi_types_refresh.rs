//! Pure-Rust C-ABI value structs for Format 2 scope cube refresh and merge (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftScopeParMergeItem` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeParMergeItemC {
    pub key_lo: u32,
    pub key_hi: u32,
    pub weight: u64,
}

/// C-ABI mirror of `SiftHandoffLen` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftHandoffLenC {
    pub shm_len: u64,
    pub raw_len: u64,
    pub disk_len: u64,
}

/// C-ABI mirror of `SiftScopeNewPart` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeNewPartC {
    pub part_gen: u64,
    pub ngranules: u32,
    pub pad0: u32,
    pub part_id: u64,
    pub phys_first: u32,
    pub pad1: u32,
}

/// C-ABI mirror of `SiftScopeOptStreamStats`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeOptStreamStatsC {
    pub dset_stream_reads: i64,
    pub dset_stream_bytes: i64,
    pub lazy_group_reads: i64,
    pub lazy_group_bytes: i64,
    pub dset_packed_bytes: i64,
    pub lazy_group_packed_bytes: i64,
    pub fanout_folds: i64,
    pub membership_spills: i64,
}

/// C-ABI mirror of `SiftScopeMonthCell`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeMonthCellC {
    pub month_id: i32,
    pub cube_off: u32,
    pub cube_len: u32,
}

/// C-ABI mirror of `SiftScopeExclFooter`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeExclFooterC {
    pub nkeys: u32,
    pub nyears: u32,
    pub nmonths: u32,
    pub ndayblocks: u32,
    pub keys_off: u64,
    pub years_off: u64,
    pub months_off: u64,
    pub dayblocks_off: u64,
}

/// C-ABI mirror of `SiftScopeYearCell`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeYearCellC {
    pub key_ord: u32,
    pub year: i32,
    pub cube_off: u64,
    pub cube_len: u32,
    pub pad: u32,
}

/// C-ABI mirror of `SiftScopeExclMonthCell`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeExclMonthCellC {
    pub month_id: i32,
    pub cube_len: u32,
    pub cube_off: u64,
}

/// C-ABI mirror of packed `SiftScopeTopKEntry` (12 bytes).
#[repr(C, packed)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeTopKEntryC {
    pub time: i64,
    pub loc: u32,
}

/// C-ABI mirror of `SiftScopeTopKEntryWide` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeTopKEntryWideC {
    pub time: i64,
    pub gidx: u32,
    pub row_ord: u16,
    pub pad: u16,
}

/// C-ABI mirror of `SiftScopeAbsorbedHdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeAbsorbedHdrC {
    pub magic: u32,
    pub nentries: u32,
    pub nrows: u64,
}

/// C-ABI mirror of `SiftScopeAbsorbedEnt`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeAbsorbedEntC {
    pub part_gen: u64,
    pub granule: u32,
    pub n: u32,
    pub off: u64,
}

/// C-ABI mirror of `SiftScopeAbsorbedDeltasHdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeAbsorbedDeltasHdrC {
    pub magic: u32,
    pub nparts: u32,
    pub seen: u64,
    pub ncells: u64,
}

/// C-ABI mirror of `SiftScopeAbsorbedDelta`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeAbsorbedDeltaC {
    pub part_gen: u64,
    pub digest: u64,
    pub off: u64,
    pub n: u64,
}

/// C-ABI mirror of `SiftScopeAbsorbedCell`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeAbsorbedCellC {
    pub granule: u32,
    pub row: u16,
    pub attnum: i16,
    pub flags: u8,
    pub pad: [u8; 7],
    pub val: i64,
}

/// C-ABI mirror of `SiftScopeMemberKey`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeMemberKeyC {
    pub member: i64,
    pub key: i64,
}

impl crate::absorbed_alg::AbsorbedEntLike for SiftScopeAbsorbedEntC {
    #[inline]
    fn part_gen(&self) -> u64 {
        self.part_gen
    }
    #[inline]
    fn granule(&self) -> u32 {
        self.granule
    }
    #[inline]
    fn count(&self) -> u32 {
        self.n
    }
    #[inline]
    fn off(&self) -> u64 {
        self.off
    }
}

impl crate::absorbed_alg::AbsorbedDeltaLike for SiftScopeAbsorbedDeltaC {
    #[inline]
    fn part_gen(&self) -> u64 {
        self.part_gen
    }
    #[inline]
    fn digest(&self) -> u64 {
        self.digest
    }
    #[inline]
    fn off(&self) -> u64 {
        self.off
    }
    #[inline]
    fn count(&self) -> u64 {
        self.n
    }
}

impl crate::absorbed_alg::AbsorbedCellLike for SiftScopeAbsorbedCellC {
    #[inline]
    fn granule(&self) -> u32 {
        self.granule
    }
    #[inline]
    fn row(&self) -> u16 {
        self.row
    }
    #[inline]
    fn attnum(&self) -> i16 {
        self.attnum
    }
    #[inline]
    fn flags(&self) -> u8 {
        self.flags
    }
    #[inline]
    fn val(&self) -> i64 {
        self.val
    }
}

impl crate::pairmap::PairLike for SiftScopeMemberKeyC {
    #[inline]
    fn member(&self) -> i64 {
        self.member
    }
    #[inline]
    fn key(&self) -> i64 {
        self.key
    }
}
