use super::*;
pub use sift_f2_agg::shared_f2_agg_abi_types::{
    CMapAttrKey, CMapReqBind, CMapReqLeaf, CUnDictPairSlot, INT4_LESS_OP, SIFT_MEM_GEN_BLOCK,
};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggDictPred {
    pub node: *const sift_abi::PgNode,
    pub attno: i16,
    pub typid: u32,
    pub typmod: i32,
    pub collid: u32,
    pub leaf: c_int,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDerivedBase {
    pub rel: *mut sift_abi::HostRel,
    pub store: *mut c_void,
    pub leaf: *mut i16,
    pub required: *mut sift_abi::PgBitmapset,
}
impl Default for CSiftDerivedBase {
    fn default() -> Self {
        Self {
            rel: core::ptr::null_mut(),
            store: core::ptr::null_mut(),
            leaf: core::ptr::null_mut(),
            required: core::ptr::null_mut(),
        }
    }
}
#[repr(C)]
#[derive(Clone, Debug)]
pub struct CSiftPreaggStored {
    pub index: *mut sift_abi::HostRel,
    pub heap: *mut sift_abi::HostRel,
    pub ledger: crate::f2::preagg::derived::abi::SiftDerivedLedger,
    pub cursor: *mut c_void,
    pub att_bloom: u64,
    pub inputs: *const sift_abi::PgBitmapset,
    pub live: bool,
    pub _pad0: [u8; 7],
    pub binding: CSiftDerivedBase,
    pub granularity: u32,
    pub has_lookup: bool,
    pub ndims: u8,
    pub _pad1: [u8; 2],
    pub cell_size: u32,
    pub _pad2: u32,
    pub derived_bytes: u64,
    pub nblocks: u32,
    pub _pad3: u32,
    pub plan_layout: CSiftPreaggBindLayout,
    pub guarded: bool,
    pub scanned: bool,
    pub rejected: bool,
    pub ledger_loaded: bool,
    pub ledger_ready: bool,
    pub open_noted: bool,
    pub attached: bool,
    pub _pad4: u8,
    pub open_cx: *mut sift_abi::HostMemCtx,
    pub dv_cx: *mut sift_abi::HostMemCtx,
    pub dv: *const c_void,
    pub dv_part_gen: u64,
    pub cd_cx: *mut sift_abi::HostMemCtx,
    pub cd: *const c_void,
    pub cd_part_gen: u64,
}
sift_pg_base::from_zeros!(CSiftPreaggStored);
/// C-ABI mirror of `SiftStoreQuals` (`src/col/f2/scan/int.h`, 56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftStoreQuals {
    pub keys: *mut sift_pg_sys::pg::ScanKeyData,
    pub nkeys: c_int,
    pub _pad0: u32,
    pub preds: *mut SiftColPred,
    pub npreds: c_int,
    pub possible: bool,
    pub recheck: bool,
    pub _pad1: [u8; 2],
    pub cx: *mut sift_abi::HostMemCtx,
    pub nrt: c_int,
    pub _pad2: u32,
    pub rt: *mut c_void,
}
sift_pg_base::from_zeros!(CSiftStoreQuals);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggVisibleParts {
    pub clean: *mut *const SiftPartDesc,
    pub cd_bloom: *mut u64,
    pub nclean: c_int,
    pub nparts: c_int,
}
sift_pg_base::from_zeros!(CSiftPreaggVisibleParts);
/// C-ABI mirror of `SiftPreaggVqual` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggVqual {
    pub always_true: bool,
    pub key_absent: bool,
    pub vartype: u32,
    pub attno: c_int,
    pub leaf: c_int,
    pub absent_zones: *mut sift_abi::PgList,
    pub excl: [SiftColPred; crate::consts::SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub nexcl: c_int,
    pub dpred: [CSiftPreaggDictPred; crate::consts::SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub ndpred: c_int,
    pub nspans: c_int,
    pub lo: [i64; crate::consts::SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub hi: [i64; crate::consts::SIFT_PREAGG_VQUAL_MAX_SPANS],
}
pub use sift_pg_f2_storage::host::{CSiftF2GranOffer, CSiftPartDescHead, GranuleOffer};
/// C-ABI mirror of `SiftKeyDict` (`src/agg/gen/gen.h`).
#[derive(Copy, Clone, Debug)]
#[repr(C)]
pub struct CPreaggKeyDict {
    pub d: sift_pg_base::abi::sift_types::SiftGranuleDict,
    pub gen_id: u64,
}
sift_pg_base::from_zeros!(CPreaggKeyDict);
impl CPreaggKeyDict {
    #[inline]
    pub const fn zero() -> Self {
        Self {
            d: sift_pg_base::abi::sift_types::SiftGranuleDict {
                n: 0,
                off: ptr::null(),
                bytes: ptr::null(),
                part: false,
                gcx_gen: 0,
            },
            gen_id: 0,
        }
    }
}
/// C-ABI mirror of `SiftPreaggScopeBind` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggScopeBind {
    pub mode: u32,
    pub scope_dim: c_int,
    pub weights: *const sift_pg_base::abi::agg_types::CSiftScopeWeights,
}
/// C-ABI mirror of `SiftPreaggBindLayout` (`src/col/f2/journal.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggBindLayout {
    pub ncubes: c_int,
    pub cube: [CSiftPreaggCubeDesc; crate::consts::SIFT_PREAGG_MAX_CUBES],
}
sift_pg_base::from_zeros!(CSiftPreaggBindLayout);
pub use self::CPreaggKeyDict as CSiftKeyDict;
