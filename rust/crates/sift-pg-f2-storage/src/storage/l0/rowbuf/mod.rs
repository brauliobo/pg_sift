pub use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_BOUND_COMPS, SIFT_KEY_ORDER_MAX};
pub mod api;
pub mod buf;
pub mod buf_granule;
pub mod cluster;
pub mod cluster_run;
use crate::f2::storage::abi::base::CColIn;
pub use crate::f2::storage::abi::consts::{
    FROZEN_TRANSACTION_ID, SIFT_CHINT_ASTEXT, SIFT_MANIFEST_TIME_COLS,
};
use crate::f2::storage::abi::granule::{CChunkOpts, CChunkRef, CStringInfoData};
pub use crate::f2::storage::l0::batch_codec::CCell;
pub(crate) use buf::*;
pub use buf_granule::*;
pub use cluster_run::*;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
impl Default for CCell {
    fn default() -> Self {
        Self {
            isnull: false,
            tag: 0,
            _pad0: [0; 6],
            i: 0,
            f: 0.0,
            s: core::ptr::null(),
            slen: 0,
            _pad1: 0,
            xp: core::ptr::null(),
            xplen: 0,
            _pad2: 0,
        }
    }
}
/// C-ABI mirror of `SiftPartSpec` (176 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartSpec {
    pub ncols: c_int,
    pub _pad0: c_int,
    pub kinds: *const c_int,
    pub nsort: c_int,
    pub _pad1: c_int,
    pub sort_cols: *const u16,
    pub sort_flags: [u8; SIFT_KEY_ORDER_MAX],
    pub sort_without_tid: bool,
    pub preagg: bool,
    pub _pad2: [u8; 6],
    pub preagg_decl: *const c_void,
    pub hints: *const u8,
    pub scales: *const u8,
    pub key_leaf: *const bool,
    pub map_key: *const bool,
    pub time_col: c_int,
    pub time_cols: [c_int; SIFT_MANIFEST_TIME_COLS],
    pub compress_alg: c_int,
    pub parent: *const i16,
    pub kll: *const c_void,
    pub skip_decl: *const u8,
    pub col_ids: *const c_void,
    pub ncol_ids: c_int,
    pub _pad3: c_int,
    pub defaults: *const c_void,
    pub defaults_len: u64,
    pub defaults_stamp: u32,
    pub _pad4: u32,
    pub spec_gen: u64,
}
pub use sift_pg_table::types::CRowBuf;
/// C-ABI mirror of `SiftClusterGate` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CClusterGate {
    pub probes: u32,
    pub since: u32,
    pub moved: bool,
    pub _pad: [u8; 3],
}
/// C-ABI mirror of `SiftGranuleKeyRange` (160 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CGranuleKeyRange {
    pub lo: [u8; SIFT_BOUND_BYTES],
    pub hi: [u8; SIFT_BOUND_BYTES],
    pub plo: [u8; SIFT_BOUND_BYTES],
    pub phi: [u8; SIFT_BOUND_BYTES],
}
pub use crate::f2::storage::abi::base::CRowVer;
/// C-ABI mirror of `SiftColRemap` (40 bytes).
pub use crate::f2::storage::abi::structs::CSiftColRemap as CColRemap;
pub use crate::f2::storage::compact::dict::CCodeMap;
/// C-ABI mirror of `SiftRows` (320 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRows {
    pub nrows: c_int,
    pub ncols: c_int,
    pub tid: *const u64,
    pub xmin: *const u32,
    pub cmin: *const u32,
    pub cols: *const CColIn,
    pub keys: *const [u8; SIFT_BOUND_BYTES],
    pub sort_cols: *const u16,
    pub sort_flags: *const u8,
    pub nsort: c_int,
    pub _pad0: c_int,
    pub key_lo: *const u8,
    pub key_hi: *const u8,
    pub preagg: bool,
    pub defer_preagg: bool,
    pub _pad1: [u8; 6],
    pub preagg_decl: *const c_void,
    pub derived: *mut c_void,
    pub preagg_share: *mut c_void,
    pub map_key: *const bool,
    pub time_col: c_int,
    pub time_cols: [c_int; SIFT_MANIFEST_TIME_COLS],
    pub part_flags: u32,
    pub compress_alg: c_int,
    pub _pad2: c_int,
    pub adopt_dicts: *const c_void,
    pub adopt_str_dicts: bool,
    pub _pad3: [u8; 7],
    pub kll: *const c_void,
    pub skip_decl: *const u8,
    pub col_ids: *const c_void,
    pub ncol_ids: c_int,
    pub _pad4: c_int,
    pub sources: *const c_void,
    pub source_order: bool,
    pub _pad5: [u8; 3],
    pub nsource_gens: c_int,
    pub granule_ends: *const u32,
    pub ngranule_ends: c_int,
    pub _pad6: c_int,
    pub compact_lineage: *const c_void,
    pub compact_lineage_len: u64,
    pub transform_event: *const c_void,
    pub transform_event_len: u64,
    pub granule_state: *const c_void,
    pub granule_state_len: u64,
    pub bulk_tail: bool,
    pub _pad7: [u8; 7],
    pub defaults: *const c_void,
    pub defaults_len: u64,
    pub defaults_stamp: u32,
    pub _pad8: u32,
    pub admission: *const c_void,
}
const _: () = assert!(core::mem::size_of::<CCell>() == 56);
const _: () = assert!(core::mem::size_of::<CPartSpec>() == 176);
const _: () = assert!(core::mem::size_of::<CClusterGate>() == 12);
const _: () = assert!(core::mem::size_of::<CGranuleKeyRange>() == 160);
const _: () = assert!(core::mem::size_of::<CCodeMap>() == 16);
const _: () = assert!(core::mem::size_of::<CColRemap>() == 40);
const _: () = assert!(core::mem::size_of::<CRows>() == 320);
#[inline]
pub(crate) fn rowbuf_is_child(rb: &CRowBuf, c: usize) -> bool {
    !rb.parent.is_null() && unsafe { *rb.parent.add(c) } >= 0
}
#[inline]
pub(crate) fn rowbuf_is_group(rb: &CRowBuf, c: usize) -> bool {
    !rb.estart.is_null() && !unsafe { *rb.estart.add(c) }.is_null()
}
#[inline]
pub(crate) fn spec_int_keys(spec: &CPartSpec) -> c_int {
    unsafe {
        let mut n = 0;
        while n < spec.nsort {
            let col = (*spec.sort_cols.add(n as usize)) as usize;
            if *spec.kinds.add(col) != crate::f2::storage::abi::granule_gp::SIFT_CELL_INT as c_int {
                break;
            }
            n += 1;
        }
        n
    }
}
#[inline]
pub unsafe fn sift_r3_rb_ctx_reset(cx: *mut sift_abi::HostMemCtx) {
    unsafe { crate::f2::storage::common::pg_mcxt_reset(cx) };
}
#[inline]
pub unsafe fn sift_r3_rb_ctx_delete(cx: *mut sift_abi::HostMemCtx) {
    unsafe { crate::f2::storage::common::pg_mcxt_delete(cx) };
}
#[inline]
unsafe fn sift_r3_host_alloc_exact_cx(
    parent: *mut sift_abi::HostMemCtx,
    name: *const c_char,
    out: *mut *mut sift_abi::HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::pg::externs::sift_r3_host_alloc_exact_cx(parent, name, out, err) }
}
#[inline]
pub unsafe fn sift_r3_rb_ctx_create_exact(
    name: *const c_char,
    err: &mut SiftErrBuf,
) -> *mut sift_abi::HostMemCtx {
    let mut cx = core::ptr::null_mut();
    let st = unsafe {
        let cur = crate::f2::storage::abi::base::sift_f2d_current_mcxt();
        sift_r3_host_alloc_exact_cx(cur, name, &mut cx, err)
    };
    if st == SiftStatus::Ok {
        cx
    } else {
        core::ptr::null_mut()
    }
}
#[inline]
pub unsafe fn sift_r3_rb_ctx_create(
    parent: *mut sift_abi::HostMemCtx,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut sift_abi::HostMemCtx {
    unsafe { crate::f2::storage::abi::base::sift_f2d_mcxt_create(parent, name, err) }
}
#[inline]
pub unsafe fn sift_r3_rb_alloc(
    cx: *mut sift_abi::HostMemCtx,
    bytes: usize,
    zero: bool,
    _huge: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe { crate::f2::storage::abi::base::sift_f2d_alloc_huge(cx, bytes, zero, err) }
}
pub use crate::f2::storage::abi::base::sift_f2d_repalloc_huge as sift_r3_rb_repalloc_huge;
#[inline]
pub unsafe fn sift_r3_rb_str_arena_init(arena: *mut c_void, cx: *mut sift_abi::HostMemCtx) {
    unsafe { crate::f2::storage::root::entry::sift_str_arena_init(arena.cast(), cx) };
}
#[inline]
pub unsafe fn sift_r3_rb_str_arena_copy(
    arena: *mut c_void,
    s: *const c_char,
    len: u32,
    out: &mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    let p = unsafe { crate::f2::storage::root::entry::sift_str_arena_copy(arena.cast(), s, len) };
    *out = p;
    Ok(())
}
#[inline]
pub unsafe fn sift_r3_rb_row_cap() -> i64 {
    unsafe { crate::c::sift_host_limit_get(c"rowbuf_rows".as_ptr(), 26_843_545) }
}
#[inline]
pub unsafe fn sift_r3_rb_elem_cap() -> u64 {
    unsafe { crate::c::sift_host_limit_get(c"rowbuf_elems".as_ptr(), 134_217_727) as u64 }
}
#[inline]
pub unsafe fn sift_r3_rb_granule_rows() -> c_int {
    unsafe { crate::c::sift_host_limit_get(c"f2_granule_rows".as_ptr(), 8192) as c_int }
}
#[inline]
pub unsafe fn sift_r3_rb_num64_datum_try(
    v: i64,
    scale: u8,
    out_ptr: &mut *const c_char,
    out_len: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut d = 0u64;
        sift_pg_base::try_status!(crate::host::sift_r3_rs_num64_datum(v, scale, &mut d, err));
        let p = d as usize as *const u8;
        let len = {
            let b0 = *p;
            if (b0 & 1) != 0 {
                u32::from(b0 >> 1)
            } else {
                let hdr = u32::from_ne_bytes([*p, *p.add(1), *p.add(2), *p.add(3)]);
                (hdr >> 2) & 0x3FFF_FFFF
            }
        };
        *out_ptr = p.cast::<c_char>();
        *out_len = len;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_r3_rb_chunk_put_tids_try(
    s: *mut CStringInfoData,
    tids: *const u64,
    n: c_int,
    rf: &mut CChunkRef,
    o: &CChunkOpts,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        use crate::f2::storage::codec::core::sift_rs_cc_buf_free;
        use crate::f2::storage::codec::granule_tid::{CSiftChunkRef, sift_rs_chunk_put_tids};
        let mut ptr = core::ptr::null_mut();
        let mut len: usize = 0;
        let mut cap: usize = 0;
        let mut cref = CSiftChunkRef::default();
        let st = sift_pg_base::guard::run_ffi(err, || {
            sift_rs_chunk_put_tids(
                opt_slice(tids, n as usize),
                n,
                o.tier,
                o.alg,
                o.framed,
                o.framed_large,
                &mut cref,
                &mut ptr,
                &mut len,
                &mut cap,
            )
        });
        sift_pg_base::try_status!(st);
        *rf = CChunkRef {
            off: cref.off,
            len: cref.len,
            enc: cref.enc,
            flags: cref.flags,
            nnonnull: cref.nnonnull,
        };
        let st2 = if len > 0 {
            crate::c::sift_host_stringinfo_append(s.cast(), ptr, len, err)
        } else {
            SiftStatus::Ok
        };
        sift_rs_cc_buf_free(ptr, len, cap);
        st2
    }
}
