use super::super::plan::SiftPreaggPlan;
use crate::host::UncommittedGuard;
use crate::preagg::derived::abi::{
    SiftConnStamp, SiftDerivedBuild, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart,
};
use crate::shared::CDerivedListHdr;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use sift_abi::xid::xid_precedes;
pub use sift_f2_preagg::api_abi_types::{CColDeltaGranMap, CPreaggStreamCaps};
pub use sift_pg_agg_exec::shared::f2::preagg_api::CPart;
pub use sift_pg_f2_storage::host::CListLookupSource;
const _: () = assert!(size_of::<CListLookupSource>() == 32);
/// C-ABI mirror of `SiftPreaggIndexSpec` (`src/col/f2/journal.h`, 19152 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggIndexSpec {
    pub granularity: c_int,
    pub _pad0: u32,
    pub plan: SiftPreaggPlan,
    pub group_leaf: c_int,
    pub _pad1: u32,
    pub dict_leaves: *mut sift_abi::PgBitmapset,
    pub image_leaves: *mut sift_abi::PgBitmapset,
    pub input_leaves: *mut sift_abi::PgBitmapset,
    pub predicate: *mut sift_abi::PgList,
    pub att_bloom: u64,
    pub stream_caps: CPreaggStreamCaps,
    pub lookup: CListLookupSource,
    pub ncond_streams: c_int,
    pub _pad2: u32,
    pub cond_streams: [[u8; 344]; 16],
}
sift_pg_base::from_zeros!(CPreaggIndexSpec);
const _: () = assert!(size_of::<CPreaggIndexSpec>() == 19152);
const _: () = assert!(offset_of!(CPreaggIndexSpec, plan) == 8);
const _: () = assert!(offset_of!(CPreaggIndexSpec, dict_leaves) == 13488);
const _: () = assert!(offset_of!(CPreaggIndexSpec, att_bloom) == 13520);
const _: () = assert!(offset_of!(CPreaggIndexSpec, lookup) == 13608);
const _: () = assert!(offset_of!(CPreaggIndexSpec, ncond_streams) == 13640);
const _: () = assert!(offset_of!(CPreaggIndexSpec, cond_streams) == 13648);
pub use sift_pg_f2_storage::host::CDerivedBase;
const _: () = assert!(size_of::<CDerivedBase>() == 32);
pub use sift_pg_f2_storage::host::CDerivedPredicate;
const _: () = assert!(size_of::<CDerivedPredicate>() == 40);
/// C-ABI mirror of `SiftPreaggPartInput` (`src/col/f2/journal.h`, 56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggPartInput {
    pub base: *const CDerivedBase,
    pub part: *const CPart,
    pub remap: *const CSiftColRemap,
    pub predicate: *const CDerivedPredicate,
    pub dv: *const CDv,
    pub cd_map: *mut c_void,
    pub local_dicts: *mut sift_abi::PgBitmapset,
}
sift_pg_base::from_zeros!(CPreaggPartInput);
const _: () = assert!(size_of::<CPreaggPartInput>() == 56);
/// C-ABI mirror of `SiftDvGran` (`src/col/f2/f2.h`, 40 bytes).
pub use crate::shared::CDvGran;
const _: () = assert!(size_of::<CDvGran>() == 40);
const _: () = assert!(offset_of!(CDvGran, rows) == 16);
/// C-ABI mirror of `SiftDv` (`src/col/f2/f2.h`, 48 bytes).
pub use crate::shared::CDv;
const _: () = assert!(size_of::<CDv>() == 48);
const _: () = assert!(offset_of!(CDv, gran) == 40);
/// C-ABI mirror of `SiftCorrRowBuf` (`src/col/f2/compact/corr_row.h`, 48 bytes).
pub use crate::shared::CCorrRowBuf;
const _: () = assert!(size_of::<CCorrRowBuf>() == 48);
/// C-ABI mirror of `SiftColRemap` (`src/col/f2/preagg/v2.h`, 40 bytes).
pub use crate::shared::CSiftColRemap;
const _: () = assert!(size_of::<CSiftColRemap>() == 40);
use sift_pg_table::leaf::CSiftF2HostOps;
const _: () = assert!(size_of::<CSiftF2HostOps>() == 112);
const _: () = assert!(offset_of!(CSiftF2HostOps, build_col_remap) == 88);
/// C-ABI mirror of `SiftPartSpec` (`src/col/f2/meta.h`, 176 bytes).
pub use crate::shared::CSiftPartSpec;
const _: () = assert!(size_of::<CSiftPartSpec>() == 176);
const _: () = assert!(offset_of!(CSiftPartSpec, map_key) == 80);
const _: () = assert!(offset_of!(CSiftPartSpec, compress_alg) == 100);
const _: () = assert!(offset_of!(CSiftPartSpec, parent) == 104);
pub use crate::shared::CColDef;
const _: () = assert!(size_of::<CColDef>() == 40);
const _: () = assert!(offset_of!(CColDef, parent) == 2);
const _: () = assert!(offset_of!(CColDef, store) == 5);
const _: () = assert!(offset_of!(CColDef, flags) == 6);
const _: () = assert!(offset_of!(CColDef, r#type) == 10);
pub use sift_pg_f2_storage::host::CColSchema;
const _: () = assert!(core::mem::size_of::<CColSchema>() == 48);
const _: () = assert!(size_of::<CColSchema>() == 48);
const _: () = assert!(offset_of!(CColSchema, ncols) == 0);
const _: () = assert!(offset_of!(CColSchema, cols) == 16);
pub use sift_pg_f2_storage::host::CF2Store;
const _: () = assert!(size_of::<CF2Store>() == 592);
const _: () = assert!(offset_of!(CF2Store, host) == 16);
const _: () = assert!(offset_of!(CF2Store, schema) == 136);
const _: () = assert!(offset_of!(CF2Store, ncols) == 180);
const _: () = assert!(offset_of!(CF2Store, natts) == 184);
const _: () = assert!(offset_of!(CF2Store, att_first) == 192);
const _: () = assert!(offset_of!(CF2Store, leaf_attno) == 200);
const _: () = assert!(offset_of!(CF2Store, headerless) == 275);
const _: () = assert!(offset_of!(CF2Store, spec) == 408);
/// C-ABI mirror of `SiftPartHeaderData` (`src/col/f2/meta.h`, 104 bytes).
pub use crate::shared::CPartHeaderData;
const _: () = assert!(size_of::<CPartHeaderData>() == 104);
const _: () = assert!(offset_of!(CPartHeaderData, part_gen) == 16);
const _: () = assert!(offset_of!(CPartHeaderData, ncols) == 30);
const _: () = assert!(offset_of!(CPartHeaderData, nrows) == 32);
const _: () = assert!(offset_of!(CPartHeaderData, ngranules) == 48);
const _: () = assert!(offset_of!(CPartHeaderData, granule_rows) == 52);
const _: () = assert!(offset_of!(CPartHeaderData, total_extents) == 72);
const _: () = assert!(offset_of!(CPartHeaderData, inline_meta_len) == 88);
const _: () = assert!(offset_of!(CPartHeaderData, extents_off) == 96);
const _: () = assert!(size_of::<CPart>() == 264);
const _: () = assert!(offset_of!(CPart, header_blk) == 136);
const _: () = assert!(offset_of!(CPart, is_packed) == 172);
const _: () = assert!(offset_of!(CPart, remote) == 176);
/// C-ABI mirror of `SiftRowBuf` (`src/col/f2/preagg/v2.h`, 272 bytes).
pub use crate::shared::CRowBuf;
const _: () = assert!(size_of::<CRowBuf>() == 272);
const _: () = assert!(offset_of!(sift_pg_f2_storage::storage::l0::rowbuf::RowBufArrays, i) == 64);
const _: () = assert!(offset_of!(sift_pg_f2_storage::storage::l0::rowbuf::RowBufArrays, isnull) == 96);
const _: () = assert!(offset_of!(sift_pg_f2_storage::storage::l0::rowbuf::RowBufArrays, parent) == 128);
const _: () = assert!(offset_of!(sift_pg_f2_storage::storage::l0::rowbuf::RowBufArrays, estart) == 168);
const _: () = assert!(offset_of!(sift_pg_f2_storage::storage::l0::rowbuf::RowBufArrays, cx) == 216);
/// C-ABI mirror of `SiftChunkRef` (`src/col/granule/filter.h`, 16 bytes).
pub use crate::abi::sift_types::SiftChunkRef as CChunkRef;
const _: () = assert!(size_of::<CChunkRef>() == 16);
const _: () = assert!(offset_of!(CChunkRef, enc) == 8);
const _: () = assert!(offset_of!(CChunkRef, flags) == 10);
/// C-ABI mirror of `SiftGranuleHeader` (`src/col/granule/filter.h`, 16-byte header + flexible chunks).
pub use crate::shared::CGranuleHeader;
const _: () = assert!(size_of::<CGranuleHeader>() == 16);
/// C-ABI mirror of `SiftGranuleView` (`src/col/granule/filter.h`, 64 bytes).
pub use crate::shared::CGranuleView;
const _: () = assert!(size_of::<CGranuleView>() == 64);
const _: () = assert!(offset_of!(CGranuleView, hdr) == 16);
/// C-ABI mirror of `SiftGranuleDict` (`src/core/scan_types.h`, 40 bytes).
pub use sift_pg_base::abi::sift_types::SiftGranuleDict as CGranuleDict;
const _: () = assert!(size_of::<CGranuleDict>() == 40);
const _: () = assert!(offset_of!(CGranuleDict, part) == 24);
/// C-ABI mirror of `SiftArrayLayout` (`src/col/granule/filter.h`, 32 bytes).
pub use crate::shared::CArrayLayout;
const _: () = assert!(size_of::<CArrayLayout>() == 32);
const _: () = assert!(offset_of!(CArrayLayout, offsets) == 24);
/// C-ABI mirror of `SiftStrCell` (`src/col/granule/filter.h`, 16 bytes).
pub use crate::abi::sift_types::CSiftStrCell as CStrCell;
const _: () = assert!(size_of::<CStrCell>() == 16);
/// C-ABI mirror of `SiftColDeltaPatch` (`src/col/granule/filter.h`, 16 bytes).
pub use crate::abi::sift_types::CSiftColDeltaPatch as CColDeltaPatch;
const _: () = assert!(size_of::<CColDeltaPatch>() == 16);
/// C-ABI mirror of `SiftDerivedOps` (`src/col/f2/derived/derived.h`, 160 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDerivedOps {
    pub kind: c_int,
    pub _pad0: u32,
    pub options: *const c_void,
    pub ordered: bool,
    pub include: bool,
    pub parallel: bool,
    pub _pad1: [u8; 5],
    pub base_error: *const c_void,
    pub allow_parallel: Option<unsafe extern "C" fn(*const crate::preagg::api::abi::CPreaggIndexSpec) -> bool>,
    pub covers: *const c_void,
    pub validate: *const c_void,
    pub prepare_build: *const c_void,
    pub prepare_concurrent_scan: *const c_void,
    pub prepare: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *const CDerivedBase,
            bool,
        ) -> *mut crate::preagg::api::abi::CPreaggIndexSpec,
    >,
    pub build_part: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *const CDerivedBase,
            *const crate::preagg::api::abi::CPreaggIndexSpec,
            *const SiftDerivedSourcePart,
            *mut SiftDerivedBuild<'_>,
        ),
    >,
    pub reuse_part:
        Option<unsafe extern "C" fn(*mut c_void, *const SiftDerivedSourcePart, *const SiftDerivedRecord) -> bool>,
    pub check_source:
        Option<unsafe extern "C" fn(*mut c_void, *const CDerivedBase, *const SiftDerivedRecord, *mut c_void) -> bool>,
    pub merge_part: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *const CDerivedBase,
            *const crate::preagg::api::abi::CPreaggIndexSpec,
            *const SiftDerivedSourcePart,
            Option<&SiftDerivedLedger>,
            *mut SiftDerivedBuild<'_>,
        ) -> bool,
    >,
    pub finish: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const crate::preagg::api::abi::CPreaggIndexSpec,
            Option<&SiftDerivedLedger>,
            *mut SiftDerivedBuild<'_>,
        ),
    >,
    pub refresh_needed: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, &SiftDerivedLedger, bool) -> bool>,
    pub build: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *const c_void,
            Option<&SiftDerivedLedger>,
            *const c_void,
            *mut c_void,
            *const c_void,
            u64,
        ) -> c_int,
    >,
    pub hash_options: *const c_void,
    pub col_delta_bloom: Option<unsafe extern "C" fn(*const crate::preagg::api::abi::CPreaggIndexSpec) -> u64>,
    pub relocate_tail:
        Option<unsafe extern "C" fn(*mut c_void, &SiftDerivedLedger, &mut UncommittedGuard, u64) -> bool>,
}
const _: () = assert!(size_of::<CDerivedOps>() == 160);
#[inline]
pub(crate) unsafe fn granule_hdr_chunk(hdr: *const CGranuleHeader, idx: usize) -> *const CChunkRef {
    const _: () = assert!(size_of::<CGranuleHeader>() == 16);
    unsafe { hdr.add(1).cast::<CChunkRef>().add(idx) }
}
/// C-ABI mirror of `SiftColMetaPageData` (`src/col/f2/meta.h`, 432 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColMetaPageData {
    pub _head: [u8; 4],
    pub format_major: u16,
    pub format_minor: u16,
    pub _pad0: [u8; 2],
    pub struct_size: u16,
    pub _pad1: [u8; 4],
    pub compat_flags: u64,
    pub ro_compat_flags: u64,
    pub _mid0: [u8; 24],
    pub manifest_version: u64,
    pub _mid1: [u8; 12],
    pub high_water: u32,
    pub _mid2: [u8; 4],
    pub npartitions: u32,
    pub total_rows: u64,
    pub _mid3: [u8; 8],
    pub total_bytes: u64,
    pub _mid4: [u8; 32],
    pub derived_link_blk: u32,
    pub nderived_links: u32,
    pub derived_link_gen: u64,
    pub _mid5: [u8; 64],
    pub failures_consec: u32,
    pub _mid6: [u8; 6],
    pub shrink_blocked: u16,
    pub _mid7: [u8; 2],
    pub inline_len: u16,
    pub _tail: [u8; 192],
}
sift_pg_base::from_zeros!(CColMetaPageData);
const _: () = assert!(size_of::<CColMetaPageData>() == 432);
const _: () = assert!(offset_of!(CColMetaPageData, format_minor) == 6);
const _: () = assert!(offset_of!(CColMetaPageData, struct_size) == 10);
const _: () = assert!(offset_of!(CColMetaPageData, compat_flags) == 16);
const _: () = assert!(offset_of!(CColMetaPageData, ro_compat_flags) == 24);
const _: () = assert!(offset_of!(CColMetaPageData, manifest_version) == 56);
const _: () = assert!(offset_of!(CColMetaPageData, high_water) == 76);
const _: () = assert!(offset_of!(CColMetaPageData, npartitions) == 84);
const _: () = assert!(offset_of!(CColMetaPageData, total_rows) == 88);
const _: () = assert!(offset_of!(CColMetaPageData, total_bytes) == 104);
const _: () = assert!(offset_of!(CColMetaPageData, derived_link_blk) == 144);
const _: () = assert!(offset_of!(CColMetaPageData, nderived_links) == 148);
const _: () = assert!(offset_of!(CColMetaPageData, derived_link_gen) == 152);
const _: () = assert!(offset_of!(CColMetaPageData, failures_consec) == 224);
const _: () = assert!(offset_of!(CColMetaPageData, shrink_blocked) == 234);
const _: () = assert!(offset_of!(CColMetaPageData, inline_len) == 238);
#[inline]
pub(crate) fn preagg_batch_target(budget: u64) -> u64 {
    (budget / 4).max(65_536).min(16_777_216 / 2)
}
/// Sets the stamps of a list header to the newest ones that a refresh checked for `record`.
pub(crate) fn certify_list_header(
    hdr: &mut CDerivedListHdr,
    ledger: Option<&SiftDerivedLedger>,
    record: &SiftDerivedRecord,
) {
    let mut stamps = hdr.stamps();
    let mut certify = |certified: &[SiftConnStamp; 2], replace: bool| {
        for (stamp, cert) in stamps.iter_mut().zip(certified).filter(|(_, cert)| cert.lineage != 0 && cert.xmin != 0) {
            if replace || (stamp.lineage == cert.lineage && xid_precedes(stamp.xmin, cert.xmin)) {
                *stamp = *cert;
            }
        }
    };
    let certified = ledger.filter(|ledger| ledger.lookup_certified);
    if let Some(ledger) = certified {
        certify(&ledger.certified_lookup, ledger.header.synced_base_manifest_version != 0);
    }
    if record.link.flags & (1 | 1 << 9) != 0 {
        certify(&record.lookup_stamp, certified.is_none());
    }
    hdr.set_stamps(&stamps);
}
