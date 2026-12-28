use crate::f2::manifest::core_ext_vis::{
    SiftRsExtlistReadArgs, sift_rs_extlist_read, sift_rs_extlist_write_guarded,
};
use crate::f2::storage::abi::base::{CExtent, CPartDesc};
use crate::f2::storage::granule::part::write_abi::CSecInput;
use crate::f2::storage::part::base::CSecDirEntry;
use crate::f2::storage::part::base::wide::sift_r3_wide_open;
use crate::f2::storage::part::packed::sift_rs_pack_read;
use crate::f2::storage::part::sec_comp::sift_rs_part_prepare_sections;
use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::{c_char, c_int, c_void};
pub use sift_abi::col::{SIFT_COLTAG_JNULL, SIFT_COLTAG_OBJECT, SIFT_COLTAG_WIDE_BLOB};
pub use sift_abi::format::{
    SIFT_CC_ALG_LZ4, SIFT_CC_ALG_NONE, SIFT_F2_FMT_2_1, SIFT_F2_FMT_2_3, SIFT_F2_FMT_2_4,
    SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT, SIFT_PART_FLAG_SCOPE,
};
pub use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_wire::page::{
    PageReader, PageWriter, SIFT_PAGE_DATA_OFFSET, SiftPageOpaque, SiftPageType, page_layout_ok,
};
pub const SIFT_PARTHDR_MAGIC: u32 = 0x5048_4432;
pub const SIFT_PARTHDR_VERSION_2_0: u16 = 1;
pub use crate::f2::consts::SIFT_PARTHDR_VERSION_2_4;
pub use crate::f2::storage::abi::consts::{SIFT_PART_F21_DYN_JSONB, SIFT_PART_F21_WIDE};
pub use crate::f2::storage::abi::consts::{SIFT_PARTHDR_VERSION_2_1, SIFT_PARTHDR_VERSION_2_3};
pub const SIFT_PART_F21_SEC_COMP: u32 = 8;
pub const SIFT_PART_F24_BLOCKED_SEC: u32 = 16;
pub const SIFT_PART_F21_KNOWN_MASK: u32 = 0x3f;
pub use crate::f2::consts::SIFT_PART_DESC_KNOWN_SECTIONS;
pub use crate::f2::storage::abi::consts::SIFT_PART_DESC_AGG_TOTALS;
pub const SIFT_PART_DESC_UNIQUE_FILTER: u32 = 0x4000;
pub use crate::abi::consts::SIFT_PART_ID_ANY;
pub use crate::f2::consts::SIFT_PACKED_MAX_SLOTS;
pub use crate::f2::consts::SIFT_PART_PACK_SLOT_SHIFT;
pub use crate::f2::consts::{SIFT_FSM_MAX_EXTENT, SIFT_INLINE_EXTENT_RESERVE};
pub use crate::f2::consts::{SIFT_PT_PACKED_PART, SIFT_PT_PARTHDR};
pub use crate::f2::storage::abi::consts::SIFT_SEC_FLAG_REQUIRED;
pub use crate::f2::storage::abi::consts::{SIFT_EXTLIST_CAP, SIFT_PT_DATA};
pub use crate::f2::storage::abi::consts::{SIFT_PACKED_MAGIC, SIFT_PACKED_VERSION};
pub const SIFT_SEC_FLAG_KNOWN_MASK: u16 = 0x1f;
pub const SIFT_WIDE_DEFAULT_GRANULE_BYTES: u32 = 10 << 20;
pub const SIFT_WIDE_MEM_SPOOL_BYTES: usize = 16 << 20;
pub use crate::f2::consts::SEC_DYN_JSONB;
pub use crate::f2::storage::abi::consts::SIFT_CHUNK_COMPRESSED;
pub use crate::f2::storage::abi::consts::{SEC_LOOKUP_DEPS, SEC_LOOKUP_RAW_CUBE};
pub const SEC_PREAGG_CONTRIB: u16 = 0x0220;
pub use crate::f2::storage::abi::consts::{
    SEC_LOOKUP_ROUTE, SEC_PREAGG_CELL_COUNTS, SEC_TIME_DAYMASK,
};
#[inline]
pub fn payload_pages(n: u64) -> u64 {
    n.div_ceil(crate::f2::storage::part::base::SIFT_PAGE_PAYLOAD as u64)
}
#[inline]
pub fn payload_bytes(np: u64) -> u64 {
    np * (crate::f2::storage::part::base::SIFT_PAGE_PAYLOAD as u64)
}
/// C-ABI mirror of `SiftPartHeaderData` (104 bytes).
pub use crate::f2::storage::abi::base::CPartHeaderData;
/// C-ABI mirror of `SiftPartWriteOut` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CPartWriteOut {
    pub total_extents: u32,
    pub extlist_pages: u32,
    pub data_pages: u64,
}
/// C-ABI mirror of `SiftPartMove` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartMove {
    pub header_blk: u32,
    pub _pad0: u32,
    pub made: *mut CExtent,
    pub nmade: c_int,
    pub _pad1: u32,
    pub freed: *mut CExtent,
    pub nfreed: c_int,
    pub _pad2: u32,
}
sift_pg_base::from_zeros!(CPartMove);
impl Default for CPartMove {
    fn default() -> Self {
        Self {
            header_blk: INVALID_BLOCK_NUMBER,
            _pad0: 0,
            made: core::ptr::null_mut(),
            nmade: 0,
            _pad1: 0,
            freed: core::ptr::null_mut(),
            nfreed: 0,
            _pad2: 0,
        }
    }
}
pub use crate::f2::storage::abi::base::CPackedSlot;
/// C-ABI mirror of `SiftPackedPageData` (272 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CPackedPageData {
    pub magic: u32,
    pub version: u16,
    pub nslots: u16,
    pub _pad0: u32,
    pub used_end: u16,
    pub _pad1: u16,
    pub slots: [CPackedSlot; 16],
}
/// C-ABI mirror of `SiftWideAdaptiveMark` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CWideAdaptiveMark {
    pub row_start: u64,
    pub cum_bytes: u64,
    pub first_granule: u32,
    pub ngranules: u32,
}
#[derive(Copy, Clone, Default, Debug)]
pub struct CDynProbe {
    pub ok: bool,
    pub is_index: bool,
    pub val_is_bool: bool,
    pub has_wide_blob_reader: bool,
    pub jsonb_att: c_int,
    pub jsonb_col: c_int,
    pub group_col: c_int,
    pub key_col: c_int,
    pub val_col: c_int,
    pub val_kind: c_int,
    pub store: *mut sift_abi::HostMemCtx,
}
const _: () = assert!(core::mem::size_of::<CPartHeaderData>() == 104);
const _: () = assert!(core::mem::size_of::<CPartWriteOut>() == 16);
const _: () = assert!(core::mem::size_of::<CPartMove>() == 40);
const _: () = assert!(core::mem::size_of::<CPackedSlot>() == 16);
const _: () = assert!(core::mem::size_of::<CPackedPageData>() == 272);
const _: () = assert!(core::mem::size_of::<CWideAdaptiveMark>() == 24);
pub const SIZEOF_SIFT_PART: usize = 264;
#[inline]
pub fn part_hdr_mut(p: *mut c_void) -> *mut CPartHeaderData {
    p.cast()
}
#[inline]
pub fn pd_ext_flags(d: *const CPartDesc) -> u8 {
    unsafe { *d.cast::<u8>().add(9) }
}
#[inline]
pub(crate) fn sift_r3_pf_crc_init() -> u32 {
    0xFFFF_FFFF
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_crc_comp(crc: u32, data: *const c_void, len: usize) -> u32 {
    let bytes = unsafe { opt_slice(data.cast::<u8>(), len) };
    sift_simd::agg::crc32c_update(crc, bytes)
}
#[inline]
pub(crate) fn sift_r3_pf_crc_fin(crc: u32) -> u32 {
    crc ^ 0xFFFF_FFFF
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_page_data(page: *mut c_char) -> *mut c_char {
    unsafe { page.add(SIFT_PAGE_DATA_OFFSET) }
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_page_get_used(page: *const c_char) -> u32 {
    let raw = unsafe { core::slice::from_raw_parts(page.cast::<u8>(), BLCKSZ) };
    u16::from_le_bytes([raw[12], raw[13]]).saturating_sub(SIFT_PAGE_DATA_OFFSET as u16) as u32
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_page_set_used(page: *mut c_char, used: u32) {
    let raw = unsafe { core::slice::from_raw_parts_mut(page.cast::<u8>(), BLCKSZ) };
    let lower = (SIFT_PAGE_DATA_OFFSET as u32 + used) as u16;
    raw[12..14].copy_from_slice(&lower.to_le_bytes());
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_page_init_part(
    page: *mut c_char,
    ptype: u16,
    part_gen: u64,
    part_id: u32,
) {
    if let Some(ty) = SiftPageType::from_u16(ptype) {
        let arr = unsafe { &mut *page.cast::<[u8; BLCKSZ]>() };
        let _ = PageWriter::init(arr, ty, part_gen, part_id);
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_page_seal(page: *mut c_char) {
    let arr = unsafe { &mut *page.cast::<[u8; BLCKSZ]>() };
    if let Ok(mut w) = PageWriter::from_existing(arr) {
        let _ = w.seal();
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_page_layout_ok(page: *const c_char) -> bool {
    page_layout_ok(unsafe { &*page.cast::<[u8; BLCKSZ]>() })
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_page_sum_ok(page: *const c_char) -> bool {
    PageReader::open(unsafe { &*page.cast::<[u8; BLCKSZ]>() })
        .map(|r| r.sum_ok())
        .unwrap_or(false)
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_page_opaque_type(page: *const c_char) -> u16 {
    SiftPageOpaque::decode(unsafe { &*page.cast::<[u8; BLCKSZ]>() }).page_type
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_page_opaque_part_id(page: *const c_char) -> u32 {
    SiftPageOpaque::decode(unsafe { &*page.cast::<[u8; BLCKSZ]>() }).part_id
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_copy_stream_page_try(
    rel: *mut HostRel,
    bw: *mut c_void,
    part_gen: u64,
    part_id: u32,
    from: u32,
    to: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut img = [0u8; BLCKSZ];
        sift_pg_base::try_status!(sift_r3_pf_blk_copy_try(
            rel,
            from,
            img.as_mut_ptr().cast(),
            err
        ));
        sift_pg_base::try_status!(sift_r3_pf_page_expect_try(
            rel,
            img.as_ptr().cast(),
            from,
            SIFT_PT_DATA,
            part_gen,
            part_id,
            err,
        ));
        let (mut fresh, mut dst) = (false, core::ptr::null_mut());
        sift_pg_base::try_status!(sift_r3_pf_bulk_page_try(
            bw,
            core::ptr::null_mut(),
            to,
            &mut fresh,
            &mut dst,
            err
        ));
        opt_slice_mut(dst.cast::<u8>(), BLCKSZ).copy_from_slice(&img);
        SiftStatus::Ok
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_prepare_sections_try(
    secs: *mut CSecInput,
    nsec: c_int,
    hdr_ver: u16,
    fmt21_flags: &mut u32,
    req_compat: &mut u64,
    cx_out: &mut *mut sift_abi::HostMemCtx,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_rs_part_prepare_sections(
                opt_slice_mut(secs.cast(), nsec as usize),
                nsec,
                hdr_ver,
                fmt21_flags,
                req_compat,
                cx_out,
            )
        })
    }
}
pub(crate) use crate::f2::storage::build::core::externs::sift_r3_bs_part_publish_caps_try as sift_r3_pf_publish_caps_try;
pub(crate) struct SiftR3PfExtlistWriteTryArgs<'a0, 'a1> {
    pub(crate) rel: *mut HostRel,
    pub(crate) part_gen: u64,
    pub(crate) part_id: u32,
    pub(crate) ext: *const CExtent,
    pub(crate) n: c_int,
    pub(crate) guard: *mut sift_abi::HostBuildGuard,
    pub(crate) out: &'a0 mut u32,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_extlist_write_try(
    SiftR3PfExtlistWriteTryArgs {
        rel,
        part_gen,
        part_id,
        ext,
        n,
        guard,
        out,
        err,
    }: SiftR3PfExtlistWriteTryArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_rs_extlist_write_guarded(rel, part_gen, part_id, ext, n, guard, out)
        })
    }
}
pub(crate) struct SiftR3PfExtlistReadTryArgs<'a0, 'a1> {
    pub(crate) rel: *mut HostRel,
    pub(crate) blk: u32,
    pub(crate) part_gen: u64,
    pub(crate) part_id: u32,
    pub(crate) n: c_int,
    pub(crate) pages_out: *mut *mut u32,
    pub(crate) npages_out: *mut c_int,
    pub(crate) out: &'a0 mut *mut CExtent,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_extlist_read_try(
    SiftR3PfExtlistReadTryArgs {
        rel,
        blk,
        part_gen,
        part_id,
        n,
        pages_out,
        npages_out,
        out,
        err,
    }: SiftR3PfExtlistReadTryArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_rs_extlist_read(SiftRsExtlistReadArgs {
                rel,
                head: blk,
                part_gen,
                part_id,
                n,
                pages: pages_out,
                npages: npages_out,
                out_ext: out,
            })
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_pack_read_try(
    _rel: *mut c_void,
    slot: *const CPackedSlot,
    src: *const c_char,
    len_out: &mut u32,
    out: &mut *mut c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || sift_rs_pack_read(slot, src, len_out, out)) }
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_wide_open_try(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || sift_r3_wide_open(rel, part, out.cast())) }
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_blk_copy_try(
    rel: *mut HostRel,
    blk: u32,
    dst: *mut c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_host_pg_blk_read_copy(rel, blk, core::ptr::null_mut(), dst.cast(), err) }
}
use crate::f2::storage::build::scan::op_dispatch::sift_host_pg_blk_read_copy;
pub use crate::f2::storage::root::stor::{
    SiftR3DynProcessGranuleTryArgs, SiftR3PfAbandonQuietArgs, SiftR3PfBulkOpenTryArgs,
    SiftR3PfPartAllocTryArgs, sift_r3_dyn_builder_create_try,
    sift_r3_dyn_builder_finish_serialize_try, sift_r3_dyn_builder_free, sift_r3_dyn_probe_rel_try,
    sift_r3_dyn_process_granule_try, sift_r3_pf_abandon_quiet, sift_r3_pf_admission_accept_try,
    sift_r3_pf_buffile_write_try, sift_r3_pf_bulk_abort, sift_r3_pf_bulk_finish_try,
    sift_r3_pf_bulk_n, sift_r3_pf_bulk_open_try, sift_r3_pf_bulk_page_try,
    sift_r3_pf_bulk_run_write_try, sift_r3_pf_call_fill_try, sift_r3_pf_desc_set_exact_mask,
    sift_r3_pf_fsm_alloc_meta_try, sift_r3_pf_holdoff_count, sift_r3_pf_manifest_new_gen_try,
    sift_r3_pf_meta_minor_try, sift_r3_pf_page_expect_try, sift_r3_pf_part_alloc_try,
    sift_r3_pf_part_write_cost_try, sift_r3_pf_point_hit_try, sift_r3_pf_preagg_cell_counts_try,
    sift_r3_pf_relname, sift_r3_pf_temp_file_limit, sift_r3_pf_tier_host_open_try,
    sift_r3_pf_write_hdr_xlog_try, sift_r3_pf_write_moved_hdr_page_try,
};
sift_pg_base::ptr_field_accessors! {
    pub fn part_secdir_mut(p: *mut c_void) -> *mut *mut CSecDirEntry = @112;
    pub fn part_extents_mut(p: *mut c_void) -> *mut *mut CExtent = @120;
    pub fn part_pagestart_mut(p: *mut c_void) -> *mut *mut u64 = @128;
    pub fn part_header_blk_mut(p: *mut c_void) -> *mut u32 = @136;
    pub fn part_extlist_pages_mut(p: *mut c_void) -> *mut *mut u32 = @144;
    pub fn part_nextlist_pages_mut(p: *mut c_void) -> *mut c_int = @152;
    pub fn part_inline_payload_mut(p: *mut c_void) -> *mut *mut c_char = @160;
    pub fn part_inline_len_mut(p: *mut c_void) -> *mut u32 = @168;
    pub fn part_is_packed_mut(p: *mut sift_pg_col::host::types::CSiftPart) -> *mut bool = @172;
    pub fn part_pack_slot_mut(p: *mut sift_pg_col::host::types::CSiftPart) -> *mut u8 = @173;
    pub fn part_remote_mut(p: *mut sift_pg_col::host::types::CSiftPart) -> *mut *mut c_void = @176;
    pub fn part_wide_mut(p: *mut c_void) -> *mut *mut c_void = @184;
    pub fn pd_part_gen_mut(d: *mut CPartDesc) -> *mut u64 = @0;
    pub fn pd_level_mut(d: *mut CPartDesc) -> *mut u8 = @8;
    pub fn pd_flags_mut(d: *mut CPartDesc) -> *mut u16 = @10;
    pub fn pd_header_blk_mut(d: *mut CPartDesc) -> *mut u32 = @12;
    pub fn pd_dv_blk_mut(d: *mut CPartDesc) -> *mut u32 = @16;
    pub fn pd_min_xid_mut(d: *mut CPartDesc) -> *mut u64 = @32;
    pub fn pd_max_xid_mut(d: *mut CPartDesc) -> *mut u64 = @40;
    pub fn pd_dv_max_xid_mut(d: *mut CPartDesc) -> *mut u64 = @48;
    pub fn pd_nrows_mut(d: *mut CPartDesc) -> *mut u64 = @56;
    pub fn pd_nbytes_mut(d: *mut CPartDesc) -> *mut u64 = @72;
    pub fn pd_tid_min_mut(d: *mut CPartDesc) -> *mut u64 = @192;
    pub fn pd_tid_max_mut(d: *mut CPartDesc) -> *mut u64 = @200;
    pub fn pd_col_delta_blk_mut(d: *mut CPartDesc) -> *mut u32 = @208;
    pub fn pd_ngranules_mut(d: *mut CPartDesc) -> *mut u32 = @224;
    pub fn pd_section_flags_mut(d: *mut CPartDesc) -> *mut u32 = @228;
}
