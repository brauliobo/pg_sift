use super::{map_cells, scan_storage};
pub use crate::abi::consts::MAX_ALLOC_SIZE;
use crate::c::{sift_host_alloc, sift_host_free, sift_host_realloc};
use core::ffi::c_void;
use core::ptr;
pub use sift_abi::format::SIFT_PAGE_PAYLOAD;
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub const SIFT_SCOPE_CHUNK_BYTES: usize = 64 * 1024;
pub use crate::f2::consts::{SIFT_SCOPE_KEY_BLOCK, SIFT_SCOPE_SECTIONS_CAP};
pub const SIFT_SCOPE_META_MAGIC: u32 = 0x5343_4D36;
pub use crate::f2::consts::{
    SEC_SCOPE_DAYBLOCKS, SEC_SCOPE_EXCL, SEC_SCOPE_HDR, SEC_SCOPE_L2_YEAR, SEC_SCOPE_MEMBER_KEYS,
    SEC_SCOPE_MONTHMAP, SIFT_ENT_ROUTE_MAGIC, SIFT_ENT_ROUTE_VER, SIFT_SEC_FOOTER_OFF64,
    SIFT_SEC_TOPK_BLOCKS, SIFT_SMETA_DICT64, SIFT_SMETA_TOPK_WIDE,
};
pub use crate::f2::scope::common::{
    SEC_SCOPE_ENT_ROUTE, SEC_SCOPE_L0_SLICE, SEC_SCOPE_L1, SEC_SCOPE_L2, SEC_SCOPE_TOPK,
};
pub const SEC_SCOPE_COW_CHUNK: u16 = 1046;
pub const SEC_SCOPE_COW_EM: u16 = 1047;
pub use crate::f2::consts::SIFT_L1_REL_OFF;
pub use crate::f2::scope::common::{SIFT_L2_HAS_MONTHMAP, SIFT_L2_HAS_TOPK, SIFT_L2_REL_OFF};
pub const SIFT_SCOPE_EXTENT_BIT: u64 = 1u64 << 63;
#[repr(transparent)]
#[derive(Debug)]
pub struct CStaticCell<T>(core::cell::UnsafeCell<T>);
unsafe impl<T> Sync for CStaticCell<T> {}
impl<T> CStaticCell<T> {
    pub const fn new(val: T) -> Self {
        Self(core::cell::UnsafeCell::new(val))
    }
    #[inline]
    pub const fn as_ptr(&self) -> *mut T {
        self.0.get()
    }
}
pub use sift_abi::ffi::CRelFileLocator;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeSection {
    pub p: *const u8,
    pub len: u64,
    pub off: u64,
    pub read: Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_void)>,
    pub arg: *mut c_void,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CScopePlaneSpan {
    pub off: u32,
    pub nrec: u32,
    pub width: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CScopeEmSpan {
    pub raw_off: u64,
    pub blob_off: u64,
    pub cube_base: u64,
    pub raw_len: u32,
    pub blob_len: u32,
    pub encoded_len: u32,
    pub entries: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftScopeEntityMonthEntry {
    pub entity_id: i64,
    pub month_id: i32,
    pub cube_len: u32,
    pub cube_off: u64,
    pub is_excl: u8,
    pub day_mask_len: u8,
    pub pad: u16,
    pub part_slot: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CScopeDeltaJournalHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub base_part_gen: u64,
    pub base_header_blk: u32,
    pub base_nbytes: u32,
    pub nkeys: u32,
    pub raw_len: u32,
    pub comp_len: u32,
    pub crc32c: u32,
    pub total_delta_bytes: u64,
    pub reserved: [u64; 2],
}
#[inline]
pub(crate) fn status_to_err(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    if st == SiftStatus::Ok {
        return Ok(());
    }
    Err(SiftError::from_err_buf(st, eb))
}
#[inline]
pub(crate) fn host_out<T: Default>(
    hook: impl FnOnce(&mut T, &mut SiftErrBuf) -> SiftStatus,
) -> Result<T, SiftError> {
    let mut out = T::default();
    let mut eb = SiftErrBuf::default();
    let st = hook(&mut out, &mut eb);
    status_to_err(st, &eb)?;
    Ok(out)
}
#[inline]
pub(crate) fn host_palloc(bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::default();
    let ptr = unsafe {
        sift_host_alloc(
            ptr::null_mut::<HostMemCtx>(),
            ptr::null_mut(),
            bytes.max(1),
            8,
            zero,
            &mut eb,
        )
    };
    if ptr.is_null() {
        return Err(if eb.status != SiftStatus::Ok as u32 {
            SiftError::from_err_buf(SiftStatus::ErrOom, &eb)
        } else {
            SiftError::oom(
                format!("out of memory allocating {bytes} bytes"),
                String::new(),
            )
        });
    }
    Ok(ptr)
}
#[inline]
pub unsafe fn host_pfree<T>(p: *mut T) {
    if !p.is_null() {
        unsafe { sift_host_free(p) };
    }
}
#[inline]
pub(crate) fn call_eb(f: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    let st = f(&mut eb);
    status_to_err(st, &eb)
}
#[inline]
pub(crate) fn run_eb(
    err: &mut SiftErrBuf,
    f: impl FnOnce(&mut SiftErrBuf) -> SiftStatus,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || call_eb(f)) }
}
pub(crate) unsafe fn host_grow_buf(
    mcxt: *mut HostMemCtx,
    buf: &mut *mut u8,
    cap: &mut usize,
    need: usize,
) -> Result<(), SiftError> {
    unsafe {
        if need <= *cap {
            return Ok(());
        }
        let bytes = need.max(1);
        let mut eb = SiftErrBuf::default();
        let new_ptr = if (*buf).is_null() {
            sift_host_alloc(mcxt, ptr::null_mut(), bytes, 8, false, &mut eb)
        } else {
            sift_host_realloc((*buf).cast(), ptr::null_mut(), bytes, &mut eb)
        };
        if new_ptr.is_null() {
            return Err(SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
        }
        *buf = new_ptr.cast::<u8>();
        *cap = need;
        Ok(())
    }
}
pub(crate) fn section_read_bytes(
    obj: *const CSiftScopeSection,
    off: u64,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    unsafe { read_section_into(obj, off, dst.len() as u64, dst.as_mut_ptr().cast()) }
}
pub(super) unsafe fn read_section_into(
    obj: *const CSiftScopeSection,
    off: u64,
    len: u64,
    dst: *mut u8,
) -> Result<(), SiftError> {
    unsafe { super::pg_leaf::sift_f2b_hook_bytes_read(obj, off, len, dst) }
}
pub(super) unsafe fn write_scope_data(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    data: *const u8,
    len: u64,
) -> Result<(), SiftError> {
    unsafe { super::pg_leaf::sift_f2b_hook_scope_write(out, data, len) }
}
pub(crate) fn scope_write_bytes(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    data: &[u8],
) -> Result<(), SiftError> {
    scope_write_slice(out, data)
}
pub(crate) fn scope_write_slice<T>(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    items: &[T],
) -> Result<(), SiftError> {
    unsafe {
        write_scope_data(
            out,
            items.as_ptr().cast(),
            core::mem::size_of_val(items) as u64,
        )
    }
}
pub(crate) fn scope_write_meta(
    out: *const crate::cube::abi::SiftScopeWriteC,
) -> (u64, bool, bool, bool) {
    let (mut len, mut hm, mut hmr, mut rr) = (0u64, false, false, false);
    unsafe {
        super::chunk::cow::sift_f2b_hook_write_meta(out, &mut len, &mut hm, &mut hmr, &mut rr)
    };
    (len, hm, hmr, rr)
}
pub(crate) fn create_temp_allocset(
    name: &core::ffi::CStr,
) -> Result<(*mut HostMemCtx, *mut HostMemCtx), SiftError> {
    let (mut cx, mut out_cx) = (ptr::null_mut(), ptr::null_mut());
    call_eb(|eb| unsafe {
        crate::status_of(
            eb,
            map_cells::sift_f2b_hook_allocset_create(name.as_ptr(), &mut cx, &mut out_cx),
        )
    })?;
    Ok((cx, out_cx))
}
#[inline]
pub(crate) unsafe fn c_slice<'a, T>(p: *const T, n: u32) -> &'a [T] {
    unsafe { crate::guard::opt_slice(p, n as usize) }
}
pub(crate) fn scope_write_try_mark_reused(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    old_off: u64,
    len: u64,
    tag: u16,
) -> Result<bool, SiftError> {
    unsafe {
        let mut ok = false;
        call_eb(|eb| {
            crate::status_of(
                eb,
                super::chunk::planes_io::sift_f2b_hook_write_mark_reused(
                    &*out, old_off, len, tag, &mut ok,
                ),
            )
        })?;
        if ok {
            super::chunk::planes_io::sift_f2b_hook_write_add_len(out, len);
        }
        Ok(ok)
    }
}
#[repr(C)]
pub(crate) struct ScopePartsRelPrefix {
    pub(crate) _predicate: *mut c_void,
    pub(crate) rel: *mut HostRel,
}
#[inline]
pub(crate) unsafe fn parts_rel(p: *const ScopePartsRelPrefix) -> *mut c_void {
    if p.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*p).rel.cast() }
    }
}
#[repr(C)]
pub(crate) struct ScopeCursorRelPrefix {
    _input: *mut c_void,
    _file: *mut c_void,
    _cx: *mut HostMemCtx,
    rel: *mut HostRel,
}
#[inline]
pub(crate) unsafe fn cursor_rel(s: *const ScopeCursorRelPrefix) -> *mut c_void {
    if s.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*s).rel.cast() }
    }
}
#[repr(C)]
pub(crate) struct ScopeFuseIndexPrefix {
    _heap: *mut HostRel,
    index: *mut HostRel,
}
#[inline]
pub(crate) unsafe fn fuse_index(fz: *const ScopeFuseIndexPrefix) -> *mut c_void {
    if fz.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*fz).index.cast() }
    }
}
#[inline]
pub(crate) unsafe fn storage_summaries(st: *const scan_storage::CSiftScopeStorage) -> *mut c_void {
    if st.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*st).summaries.cast() }
    }
}
pub use crate::shared::CScopeChunkExtent;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CScopeNewPart {
    pub part_gen: u64,
    pub ngranules: u32,
    pub _pad0: u32,
    pub part_id: u64,
    pub phys_first: u32,
    pub _pad1: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CScopePartitionV3 {
    pub partition_id: u64,
    pub generation_runs_off: u64,
    pub generation_runs_count: u64,
    pub key_directory_off: u64,
    pub key_count: u64,
}
sift_pg_base::from_zeros!(CScopePartitionV3);
pub use crate::shared::CSiftByteRange;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct CSiftScopeMemberKey {
    pub member: i64,
    pub key: i64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftScopePartMapEntry {
    pub part_gen: u64,
    pub base_granule_idx: u32,
    pub ngranules: u32,
}
#[inline]
pub(crate) unsafe fn host_alloc_cur(bytes: usize, zero: bool, err: *mut SiftErrBuf) -> *mut u8 {
    unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes, 0, zero, err) }
}
#[inline]
pub(crate) unsafe fn mcxt_create_child(
    name: &core::ffi::CStr,
    exact: bool,
    err: &mut SiftErrBuf,
) -> Result<*mut HostMemCtx, SiftStatus> {
    let parent = super::pg_leaf::sift_host_current_mcxt();
    let mut cx = ptr::null_mut();
    let rs = unsafe {
        crate::scope::store::pg::sift_pg_mcxt_create(parent, name.as_ptr(), exact, &mut cx, err)
    };
    if rs != SiftStatus::Ok {
        Err(rs)
    } else {
        Ok(cx)
    }
}
#[inline]
pub(crate) unsafe fn mcxt_create_switch(
    rel: *mut HostRel,
    name: &core::ffi::CStr,
    exact: bool,
) -> (*mut c_void, *mut HostMemCtx) {
    let mut cx = ptr::null_mut();
    let old = unsafe {
        let cur = super::pg_leaf::sift_host_current_mcxt();
        sift_pg_base::pg::frame::pg_rs_call(rel, |eb| {
            crate::scope::store::pg::sift_pg_mcxt_create(cur, name.as_ptr(), exact, &mut cx, eb)
        });
        crate::scope::store::pg::sift_pg_mcxt_switch(cx)
    };
    (cx.cast(), old)
}
#[inline]
pub(crate) const fn meas_mask_low_bits(nb: u32) -> crate::scope::store::over::core::CSiftMeasMask {
    let w = if nb >= 128 {
        [u64::MAX, u64::MAX]
    } else if nb >= 64 {
        [u64::MAX, (1u64 << (nb - 64)) - 1]
    } else {
        [(1u64 << nb) - 1, 0]
    };
    crate::scope::store::over::core::CSiftMeasMask { w }
}
#[inline]
pub(crate) fn host_alloc_cur_a8(bytes: usize, zero: bool) -> *mut u8 {
    let mut eb = SiftErrBuf::default();
    unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes, 8, zero, &mut eb) }
}
#[inline]
pub(crate) unsafe fn host_alloc_in(
    cx: *mut HostMemCtx,
    bytes: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> *mut u8 {
    unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes, 0, zero, err) }
}
pub(crate) fn union_u16(a: &[u16], b: &[u16], out: &mut [u16]) -> u32 {
    let (mut i, mut j, mut k) = (0usize, 0usize, 0usize);
    let push = |out: &mut [u16], k: &mut usize, v: u16| {
        if *k < out.len() && (*k == 0 || out[*k - 1] != v) {
            out[*k] = v;
            *k += 1;
        }
    };
    while i < a.len() && j < b.len() && k < out.len() {
        let v = if a[i] < b[j] {
            i += 1;
            a[i - 1]
        } else if b[j] < a[i] {
            j += 1;
            b[j - 1]
        } else {
            i += 1;
            j += 1;
            a[i - 1]
        };
        push(out, &mut k, v);
    }
    for &x in &a[i..] {
        if k >= out.len() {
            break;
        }
        push(out, &mut k, x);
    }
    for &x in &b[j..] {
        if k >= out.len() {
            break;
        }
        push(out, &mut k, x);
    }
    k as u32
}
pub(crate) unsafe fn horizon_begin_pair(rel: *mut HostRel, summary: *mut sift_abi::HostRel) {
    if summary != rel.cast() {
        unsafe {
            sift_pg_base::pg::frame::pg_rs_call(rel, |eb| {
                crate::try_status!(crate::status_of(
                    eb,
                    crate::scope::store::pg::sift_pg_horizon_vac_begin(rel)
                ));
                let s2 = crate::status_of(
                    eb,
                    crate::scope::store::pg::sift_pg_horizon_vac_begin(summary),
                );
                if s2 != SiftStatus::Ok {
                    crate::host::sift_horizon_vacuum_read_end(rel);
                    return s2;
                }
                SiftStatus::Ok
            });
        }
    }
}
#[inline]
pub(crate) unsafe fn free_nonnull_ptrs(ptrs: &[*mut c_void]) {
    for &p in ptrs {
        if !p.is_null() {
            unsafe { sift_host_free(p) };
        }
    }
}
