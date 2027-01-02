#[cfg(feature = "host-pg")]
use core::ffi::c_void;
#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_int};
#[cfg(feature = "host-pg")]
use sift_abi::HostMemCtx;
#[cfg(feature = "host-pg")]
use sift_abi::ffi::CRelFileLocator;
#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::frame::pg_rs_call;
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftColDef` (`src/col/api/leaf.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColDef {
    pub id: i16,
    pub parent: i16,
    pub kind: u8,
    pub store: u8,
    pub flags: u16,
    pub attno: i16,
    pub r#type: u8,
    pub _pad0: [u8; 5],
    pub path: *const c_char,
    pub scale: u8,
    pub lanes: u8,
    pub lane: u8,
    pub _pad1: [u8; 5],
    pub name: *const c_char,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CColDef);
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CColPred;
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CColPred>() == 32);
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CColValue;
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CColValue>() == 48);
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CDvXmaxEntry;
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CDvXmaxEntry>() == 8);
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CGranuleDesc;
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CGranuleDesc>() == 64);
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CPartDesc;
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CPartDesc>() == 312);
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CPartHeaderData;
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CPartHeaderData>() == 104);
#[cfg(feature = "host-pg")]
pub use sift_table_f2::types_storage_wire_types::{CPendDelRec, CSiftMarkRange};
pub use sift_table_f2::types_storage_wire_types::{SIFT_F2_MAX_RANGES, SIFT_PD_CHAIN_ALL};
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CPendDelRec>() == 16);
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CRangeZone;
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CRangeZone>() == 48);
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CSecDirEntry;
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSecDirEntry>() == 24);
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CVariantExcSummary;
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CVariantExcSummary>() == 16);
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CGranuleHeader;
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CGranuleHeader>() == 16);
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CGranulePartDict;
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CGranulePartDict>() == 40);
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CGranuleView;
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CGranuleView>() == 64);
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CLoadDictFn;
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CPartDicts;
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CPartDicts>() == 24);
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftColRemap` (`src/col/f2/preagg/v2.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColRemap {
    pub ncols: c_int,
    pub _pad0: u32,
    pub phys: *const i16,
    pub missing: *const c_void,
    pub num64_scale: *const i16,
    pub incomplete: bool,
    pub _pad1: [u8; 7],
}
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftColRemap>() == 40);
#[cfg(feature = "host-pg")]
pub type CSiftColSchema<Col = crate::types::CColDef> = sift_pg_base::abi::shared_types::CSiftColSchema<Col>;
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftColSchema>() == 48);
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftCompactCut` (`src/col/f2/f2.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactCut {
    pub slot: c_int,
    pub _pad0: u32,
    pub at: i64,
    pub tier: bool,
    pub _pad1: [u8; 3],
    pub epoch_kind: c_int,
    pub epoch_mult: u32,
    pub _pad2: u32,
    pub time_unit: i64,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CSiftCompactCut);
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftCompactCut>() == 40);
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CSiftF2PartPin;
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftF2PartPin>() == 720);
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftF2Rel` (`src/col/f2/f2.h`, 312 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftF2Rel {
    ncols: c_int,
    _pad0: u32,
    kinds: *mut i32,
    hints: *mut u8,
    scales: *mut u8,
    key_cols: [u16; 8],
    nkey: c_int,
    _pad1: u32,
    parent: *mut i16,
    key_leaf: *mut bool,
    key: *mut *const c_char,
    key_len: *mut u16,
    key_attno: *mut i16,
    pub has_keys: bool,
    pub has_groups: bool,
    _pad2: [u8; 6],
    pub time_unit: [i64; 2],
    pub epoch_kind: c_int,
    pub epoch_mult: u32,
    kll: *mut c_void,
    pub spec: sift_pg_base::abi::sift_types::CSiftPartSpec,
}
#[cfg(feature = "host-pg")]
#[derive(Debug)]
pub struct RelationColumns<'a> {
    pub kinds: &'a mut [i32],
    pub hints: &'a mut [u8],
    pub scales: &'a mut [u8],
    pub parent: &'a mut [i16],
    pub key_leaf: &'a mut [bool],
    pub key: &'a mut [*const c_char],
    pub key_len: &'a mut [u16],
    pub key_attno: &'a mut [i16],
}

#[cfg(feature = "host-pg")]
macro_rules! rel_col_slice {
    ($self:expr, $field:ident) => {{
        // SAFETY: set_arrays and from_store provide self.ncols immutable entries per present array.
        unsafe { sift_pg_base::view::slice_i32($self.$field, $self.ncols) }
    }};
}

#[cfg(feature = "host-pg")]
impl CSiftF2Rel {
    pub fn allocate_columns<'a>(
        cx: sift_pg_base::pg::McxtRef<'a>,
        n: usize,
    ) -> Result<RelationColumns<'a>, sift_host::SiftError> {
        use sift_pg_base::pg::McxtOps;
        Ok(RelationColumns {
            kinds: cx.alloc_zeroed_slice(n)?,
            hints: cx.alloc_zeroed_slice(n)?,
            scales: cx.alloc_zeroed_slice(n)?,
            parent: cx.alloc_zeroed_slice(n)?,
            key_leaf: cx.alloc_zeroed_slice(n)?,
            key: cx.alloc_zeroed_slice(n)?,
            key_len: cx.alloc_zeroed_slice(n)?,
            key_attno: cx.alloc_zeroed_slice(n)?,
        })
    }

    #[inline]
    pub const fn ncols(&self) -> usize {
        if self.ncols < 0 { 0 } else { self.ncols as usize }
    }

    #[inline]
    pub const fn nkey(&self) -> usize {
        if self.nkey < 0 {
            0
        } else if (self.nkey as usize) > 8 {
            8
        } else {
            self.nkey as usize
        }
    }

    #[inline]
    pub fn key_cols(&self) -> &[u16] {
        &self.key_cols[..self.nkey()]
    }

    #[inline]
    pub fn kinds(&self) -> &[i32] {
        rel_col_slice!(self, kinds)
    }

    #[inline]
    pub fn hints(&self) -> &[u8] {
        rel_col_slice!(self, hints)
    }

    #[inline]
    pub fn scales(&self) -> &[u8] {
        rel_col_slice!(self, scales)
    }

    #[inline]
    pub fn parent(&self) -> &[i16] {
        rel_col_slice!(self, parent)
    }

    #[inline]
    pub fn key_leaf(&self) -> &[bool] {
        rel_col_slice!(self, key_leaf)
    }

    #[inline]
    pub fn key_attno(&self) -> &[i16] {
        rel_col_slice!(self, key_attno)
    }

    #[inline]
    pub fn key_len(&self) -> &[u16] {
        rel_col_slice!(self, key_len)
    }

    #[inline]
    pub fn key_leaf_entry(&self, col: usize) -> Option<(i16, &[u8])> {
        if !self.key_leaf().get(col).copied().unwrap_or(false) {
            return None;
        }
        let attno = *self.key_attno().get(col)?;
        let klen = usize::from(*self.key_len().get(col)?);
        let key_ptr = *rel_col_slice!(self, key).get(col)?;
        // SAFETY: `key_ptr` holds `klen` bytes of the column's JSON path.
        let bytes = unsafe { sift_pg_base::guard::opt_slice(key_ptr.cast::<u8>(), klen) };
        Some((attno, bytes))
    }

    /// # Safety
    /// The columns and their key strings stay initialized and immutable in the relation context.
    /// The relation is in its final location and all arrays have the same column count.
    pub fn set_arrays(&mut self, columns: RelationColumns<'_>, keys: &[u16]) {
        self.ncols = columns.kinds.len() as c_int;
        self.kinds = columns.kinds.as_mut_ptr();
        self.hints = columns.hints.as_mut_ptr();
        self.scales = columns.scales.as_mut_ptr();
        self.parent = columns.parent.as_mut_ptr();
        self.key_leaf = columns.key_leaf.as_mut_ptr();
        self.key = columns.key.as_mut_ptr();
        self.key_len = columns.key_len.as_mut_ptr();
        self.key_attno = columns.key_attno.as_mut_ptr();
        self.key_cols[..keys.len()].copy_from_slice(keys);
        self.nkey = keys.len() as c_int;
        self.spec.ncols = self.ncols;
        self.spec.nsort = self.nkey;
        self.spec.sort_cols = self.key_cols.as_ptr();
        self.spec.kinds = self.kinds;
        self.spec.hints = self.hints;
        self.spec.scales = self.scales;
        if self.has_keys {
            self.spec.key_leaf = self.key_leaf;
        }
        if self.has_groups {
            self.spec.parent = self.parent;
        }
        self.kll = self.spec.kll.cast_mut();
    }

    /// # Safety
    /// `sr`'s per-column pointers must outlive the returned `CSiftF2Rel`.
    #[inline]
    pub fn from_store(sr: &CSiftF2Store) -> Self {
        let mut rel: Self = sift_pg_base::zero::FromZeros::new_zeroed();
        rel.ncols = sr.ncols;
        rel.kinds = sr.kinds;
        rel.hints = sr.hints;
        rel.scales = sr.scales;
        rel.key_cols = sr.key_cols;
        rel.nkey = sr.nkey;
        rel.parent = sr.parent;
        rel.key_leaf = sr.key_leaf;
        rel.time_unit = sr.time_unit;
        rel.spec = sr.spec;
        rel
    }
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CSiftF2Rel);
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftF2Rel>() == 312);
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftF2Store` (`src/col/f2/part/ffi.h`, 592 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2Store {
    pub relid: u32,
    pub locator: CRelFileLocator,
    pub host: *const crate::leaf::CSiftF2HostOps,
    pub cx: *mut HostMemCtx,
    pub row_cx: *mut HostMemCtx,
    pub opts: crate::types::CSiftF2StoreOpts,
    pub schema: *mut crate::types::CSiftColSchema,
    pub shred: *mut c_void,
    pub paths: *mut c_void,
    pub path_first: *mut c_int,
    pub path_def: *mut crate::types::CColDef,
    pub schema_hash: u32,
    pub ncols: c_int,
    pub natts: c_int,
    pub _pad0: u32,
    pub att_first: *mut c_int,
    pub leaf_attno: *mut i16,
    pub kinds: *mut i32,
    pub hints: *mut u8,
    pub scales: *mut u8,
    pub parent: *mut i16,
    pub key_leaf: *mut bool,
    pub key_name: *mut *const c_char,
    pub key_len: *mut u16,
    pub key_attno: *mut i16,
    pub has_keys: bool,
    pub has_groups: bool,
    pub has_jsonb: bool,
    pub headerless: bool,
    pub key_cols: [u16; 8],
    pub nkey: c_int,
    pub time_unit: [i64; 2],
    pub epoch_kind: c_int,
    pub epoch_mult: u32,
    pub nscopes: c_int,
    pub _pad1: u32,
    pub scopes: *mut c_void,
    pub nconns: c_int,
    pub _pad2: u32,
    pub conns: *mut c_void,
    pub packers: *mut c_void,
    pub npackers: c_int,
    pub _pad3: u32,
    pub comp_policy: *mut c_void,
    pub skip_policy: *mut c_void,
    pub sketch_policy: *mut c_void,
    pub opfamily: *mut u32,
    pub eq_opno: *mut u32,
    pub spec: sift_pg_base::abi::sift_types::CSiftPartSpec,
    pub host_data: *mut c_void,
}
#[cfg(feature = "host-pg")]
#[derive(Copy, Clone, Debug)]
pub struct StoreSlices<'a> {
    pub att_first: &'a [c_int],
    pub path_first: &'a [c_int],
    pub leaf_attno: &'a [i16],
    pub kinds: &'a [i32],
    pub hints: &'a [u8],
    pub scales: &'a [u8],
    pub path_def: &'a [crate::types::CColDef],
}
#[cfg(feature = "host-pg")]
impl CSiftF2Store {
    #[inline]
    pub fn slices(&self) -> StoreSlices<'_> {
        let (ncols, natts1) = (self.ncols.max(0) as usize, (self.natts.max(0) as usize) + 1);
        unsafe {
            StoreSlices {
                att_first: sift_pg_base::guard::opt_slice(self.att_first, natts1),
                path_first: sift_pg_base::guard::opt_slice(self.path_first, natts1),
                leaf_attno: sift_pg_base::guard::opt_slice(self.leaf_attno, ncols),
                kinds: sift_pg_base::guard::opt_slice(self.kinds, ncols),
                hints: sift_pg_base::guard::opt_slice(self.hints, ncols),
                scales: sift_pg_base::guard::opt_slice(self.scales, ncols),
                path_def: sift_pg_base::guard::opt_slice(self.path_def, ncols),
            }
        }
    }
}
#[cfg(feature = "host-pg")]
impl sift_pg_base::pg::Held for CSiftF2Store {
    const KIND: &'static str = "column store";
}
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftF2Store>() == 592);
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftF2StoreOpts` (`src/col/f2/part/ffi.h`, 96 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2StoreOpts {
    pub key_order: *mut c_char,
    pub paths: *mut c_char,
    pub compression: *mut c_char,
    pub scope: *mut c_char,
    pub connect: *mut c_char,
    pub preagg: *mut c_char,
    pub sketches: *mut c_char,
    pub skip_index: *mut c_char,
    pub time_slice: *mut c_char,
    pub compact_l0_threshold: c_int,
    pub _pad0: u32,
    pub dead_scale_factor: f64,
    pub dead_rewrite_pct: c_int,
    pub auto_maint: bool,
    pub vacuum_truncate: bool,
    pub track_changes: bool,
    pub _pad1: u8,
}
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftF2StoreOpts>() == 96);
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftKeyPlan` (`src/col/f2/key/plan.h`, 1368 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeyPlan {
    pub state: c_int,
    pub n: c_int,
    pub range: [crate::types::CSiftMarkRange; 16],
    pub extra: *mut crate::types::CSiftMarkRange,
    pub cap: c_int,
    pub _pad0: u32,
    pub lead: *mut c_void,
    pub prefix_cols: c_int,
    pub range_col: bool,
    pub _pad1: [u8; 3],
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CSiftKeyPlan);
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftKeyPlan>() == 1368);
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftMarkRange>() == 83);
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CSiftPart;
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftPart>() == 264);
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftPartTailView>() == 264);
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftPartitionEntry` (`src/core/f2/meta.h`, 192 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartitionEntry {
    pub part_id: u64,
    pub key_lo: [u8; 40],
    pub key_hi: [u8; 40],
    pub manifest_blk: u32,
    pub nparts: u32,
    pub manifest_gen: u64,
    pub l0_slab_blk: u32,
    pub pend_del_blk: u32,
    pub flags: u32,
    pub l1_count_low: u16,
    pub l0_count: u16,
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub min_xid: u64,
    pub max_xid: u64,
    pub time_min: [i64; 2],
    pub time_max: [i64; 2],
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CSiftPartitionEntry);
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftPartitionEntry>() == 192);
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftF2Loc` (`src/col/f2/part/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2Loc {
    pub entry: crate::types::CSiftPartitionEntry,
    pub gb: *mut c_void,
    pub row: u16,
    pub _pad0: [u8; 6],
    pub captured_version: u64,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CSiftF2Loc);
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftColDeltaGranMap` (`src/core/f2/ffi.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaGranMap {
    pub granule_id: u32,
    pub npatches: u32,
    pub attnum_bloom: u64,
    pub delta_cut: u64,
    pub patches: *mut sift_pg_base::abi::sift_types::CSiftColDeltaPatch,
    pub under: *const CSiftColDeltaGranMap,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CSiftColDeltaGranMap);
#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftColDeltaGranMap>() == 40);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2Cell {
    pub isnull: bool,
    pub tag: u8,
    pub _pad: [u8; 6],
    pub i: i64,
    pub f: f64,
    pub s: sift_pg_base::abi::sift_types::CSiftStrCell,
}
sift_pg_base::from_zeros!(CF2Cell);
