//! C-ABI FFI cutover for `src/col/f2/sink/ext_slice.c` + shared `SiftF2Pull` ABI helpers
//! (`src/col/f2/sink/ext_int.h`, `ext.h`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_f2_agg::scan::{
    SIFT_COLTAG_ARRAY, SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_NUMBER, SIFT_COLTAG_STRING,
    fill_jtype_slice, jtype_name, pull_holds_payload, pull_vec_cell_size,
};
use sift_vec::{VEC_PAD, VEC_WORDS};

use crate::agg_core::exec::CSiftGranuleDict;
use crate::agg_core::exec::f2_bridge_stream::sift_f2_pull_nan_reset;
use crate::agg_core::exec::f2_bridge_stream::sift_f2_pull_put_nan;
use crate::agg_core::exec::f2_proj::{CSiftCell, SIFT_CELL_F8, SIFT_CELL_INT};
use crate::agg_core::exec::{
    CSiftStrView, CSiftStrViewTail, CSiftVec, SVEC_BOOL, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64,
    SVEC_STRVIEW,
};
use crate::f2_source::agg_small::{
    CSiftF2ExtBatch, CSiftF2PullCol, CSiftF2PullMask, CSiftVexprMaskIn,
};
use crate::f2e_f2agg_ffi::host_alloc_in;

pub const SIFT_F2_PULL_MAX_CHILD: usize = 16;
pub const SIFT_F2_PULL_SIZE: usize = 6048;
pub const SIFT_GRAN_VEC_CURSOR_SIZE: usize = 272;
pub(crate) use crate::abi::SIFT_CDCOL_IS_NULL;
pub use crate::f2::storage::abi::consts::SIFT_CDCOL_HAS_TAG;
pub use crate::f2_source::consts::SIFT_CDCOL_GROUP_REPLACE;
pub const SIFT_MASK_BITS: u32 = 2;
pub const SIFT_MASK_ALL_ONE: u32 = 1;

// Exact measured byte offsets in `struct SiftF2Pull` (`ext_int.h`, verified by StaticAssertDecl).
pub const OFF_INDEX: usize = 0;
pub const OFF_HOST: usize = 8;
pub const OFF_TBL: usize = 16;
pub const OFF_KINDS: usize = 24;
pub const OFF_KEY_LEAF: usize = 32;
pub const OFF_SNAP: usize = 40;
pub const OFF_PLAN: usize = 584;
pub const OFF_SPEC: usize = 592;
pub const OFF_CX: usize = 760;
pub const OFF_ECX: usize = 768;
pub const OFF_PCX: usize = 776;
pub const OFF_GCX: usize = 784;
pub const OFF_GCX_GEN: usize = 792;
pub const OFF_STAGED_PX: usize = 800;
pub const OFF_ENT: usize = 808;
pub const OFF_PI: usize = 812;
pub const OFF_SLAB_PENDING: usize = 816;
pub const OFF_L0_HEAD: usize = 820;
pub const OFF_E: usize = 824;
pub const OFF_LIST: usize = 832;
pub const OFF_PX: usize = 840;
pub const OFF_PIN: usize = 848;
pub const OFF_PART: usize = 856;
pub const OFF_PD: usize = 864;
pub const OFF_DIR: usize = 872;
pub const OFF_DV: usize = 880;
pub const OFF_TIX: usize = 888;
pub const OFF_CD: usize = 896;
pub const OFF_GM: usize = 904;
pub const OFF_G: usize = 912;
pub const OFF_PRUNE: usize = 920;
pub const OFF_AHEAD: usize = 4536;
pub const OFF_AHEAD_N: usize = 4568;
pub const OFF_AHEAD_AT: usize = 4572;
pub const OFF_STATS: usize = 5400;
pub const OFF_N: usize = 5624;
pub const OFF_OFF: usize = 5628;
pub const OFF_IS_SLAB: usize = 5632;
pub const OFF_SLAB_VISIBLE: usize = 5633;
pub const OFF_LG: usize = 5640;
pub const OFF_GV: usize = 5744;
pub const OFF_RB: usize = 5808;
pub const OFF_TIDS: usize = 5816;
pub const OFF_LIVE: usize = 5824;
pub const OFF_POISON: usize = 5832;
pub const OFF_GRP: usize = 5840;
pub const OFF_CUR: usize = 5848;
pub const OFF_CUR_ON: usize = 5856;
pub const OFF_CHILD_CUR: usize = 5864;
pub const OFF_NCHILD_CUR: usize = 5872;
pub const OFF_VEC: usize = 5880;
pub const OFF_VALID: usize = 5888;
pub const OFF_NAN: usize = 5896;
pub const OFF_BOOLS: usize = 5904;
pub const OFF_MASKS: usize = 5912;
pub const OFF_MBITS: usize = 5920;
pub const OFF_MCUR: usize = 5928;
pub const OFF_MCUR_ON: usize = 5936;
pub const OFF_ES: usize = 5944;
pub const OFF_OUT: usize = 5952;
pub const OFF_SLICE_OFF: usize = 6024;
pub const OFF_XTAG: usize = 6032;
pub const OFF_CHUNKS: usize = 6040;

// Offsets inside `SiftF2PullStats` (224 bytes).
pub const STAT_PARTITIONS_SKIPPED: usize = 0;
pub const STAT_PARTS_SKIPPED: usize = 8;
pub const STAT_ELEM_SKIPPED: usize = 128;
pub const STAT_ELEM_DICT_SKIPPED: usize = 136;
pub const STAT_ELEM_ELIDED: usize = 144;
pub const STAT_GRANULES_READ: usize = 152;
pub const STAT_CHILD_CHUNKS: usize = 160;
pub const STAT_CHILD_STREAMS_SKIPPED: usize = 168;
pub const STAT_CHILD_DICT_GRANULES: usize = 176;
pub const STAT_CHILD_DICT_SPARSE: usize = 184;
pub const STAT_CHILD_STR_GRANULES: usize = 192;
pub const STAT_DIRTY_ROWS: usize = 200;
pub const STAT_AIO_BATCHES: usize = 208;
pub const STAT_AIO_BLOCKS: usize = 216;

use crate::f2_source::err_failed;
use sift_abi::SiftErrBuf;
pub use sift_abi::ffi::CSiftArrayLayout;

/// C-ABI mirror of `PullGroup` (`ext_int.h`, 520 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPullGroup {
    pub has_layout: bool,
    pub lay: CSiftArrayLayout,
    pub doc_valid: *mut u64,
    pub child_data: [*mut c_void; SIFT_F2_PULL_MAX_CHILD],
    pub child_valid: [*mut u64; SIFT_F2_PULL_MAX_CHILD],
    pub child_type: [u32; SIFT_F2_PULL_MAX_CHILD],
    pub child_dict: [*mut CSiftGranuleDict; SIFT_F2_PULL_MAX_CHILD],
    pub n_elems: u32,
    pub runs: *mut [u32; 2],
    pub nruns: c_int,
    pub every_elem: bool,
}

/// C-ABI mirror of `SiftF2PullGroup` (`ext.h`, 272 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2PullGroup {
    pub leaf: c_int,
    pub image: u32,
    pub absent_empty: bool,
    pub nchild: c_int,
    pub child: [CSiftF2PullCol; SIFT_F2_PULL_MAX_CHILD],
}

/// C-ABI mirror of `SiftF2PullSpec` (`ext.h`, 168 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2PullSpec {
    pub ncols: c_int,
    pub col: *mut CSiftF2PullCol,
    pub nmasks: c_int,
    pub mask: *mut CSiftF2PullMask,
    pub ngroups: c_int,
    pub group: *mut CSiftF2PullGroup,
    pub npred: c_int,
    pub pred: *const c_void,
    pub nzones: c_int,
    pub zones: *const c_void,
    pub nelem_pred: c_int,
    pub elem_pred: *const c_void,
    pub gran_sink: Option<unsafe extern "C" fn(*mut c_void, *const c_void) -> bool>,
    pub gran_flush: Option<unsafe extern "C" fn(*mut c_void)>,
    pub gran_arg: *mut c_void,
    pub gran_bail: *const bool,
    pub router: *const c_void,
    pub skip_gens: *const u64,
    pub nskip_gens: c_int,
    pub plan: *const c_void,
    pub skip_slabs: bool,
}

/// C-ABI mirror of `SiftF2ElemStream` (`ext.h`, 520 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2ElemStream {
    pub layout: CSiftArrayLayout,
    pub n_elems: u32,
    pub elem_lo: u32,
    pub elem_hi: u32,
    pub child_data: [*const c_void; SIFT_F2_PULL_MAX_CHILD],
    pub child_valid: [*const u64; SIFT_F2_PULL_MAX_CHILD],
    pub child_type: [u32; SIFT_F2_PULL_MAX_CHILD],
    pub child_dict: [*const CSiftGranuleDict; SIFT_F2_PULL_MAX_CHILD],
    pub poison: *const u64,
    pub doc_valid: *const u64,
    pub gcx_gen: u64,
}

/// C-ABI mirror of `SiftF2PullHost` (`ext_int.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2PullHost {
    pub advance: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    pub fill_slice: Option<unsafe extern "C" fn(*mut c_void, u16, u16)>,
    pub payload: Option<unsafe extern "C" fn(*mut c_void, c_int, u32, *mut u32) -> *const c_char>,
    pub end: Option<unsafe extern "C" fn(*mut c_void)>,
    pub visible: bool,
}

/// C-ABI mirror of `SiftColDeltaPatch` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub union CDPatchVal {
    pub i: i64,
    pub f: f64,
    pub s: *const c_char,
}

impl core::fmt::Debug for CDPatchVal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CDPatchVal").finish_non_exhaustive()
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaPatch {
    pub row_ordinal: u16,
    pub attnum: i16,
    pub flags: u8,
    pub tag: u8,
    pub vlen: u16,
    pub val: CDPatchVal,
}

const _: () = {
    assert!(size_of::<CSiftArrayLayout>() == 32);
    assert!(size_of::<CPullGroup>() == 520);
    assert!(size_of::<CSiftF2PullGroup>() == 272);
    assert!(size_of::<CSiftF2PullSpec>() == 168);
    assert!(size_of::<CSiftF2ElemStream>() == 520);
    assert!(size_of::<CSiftF2PullHost>() == 40);
    assert!(size_of::<CSiftColDeltaPatch>() == 16);
    assert!(size_of::<CSiftF2ExtBatch>() == 72);
};

#[inline]
pub(crate) unsafe fn pull_field<T: Copy>(p: *const c_void, off: usize) -> T {
    // SAFETY: caller ensures `p` points to a valid `SiftF2Pull` and `off` matches C layout.
    unsafe { ptr::read(p.cast::<u8>().add(off).cast::<T>()) }
}

#[inline]
pub(crate) unsafe fn pull_field_mut<T>(p: *mut c_void, off: usize) -> *mut T {
    // SAFETY: caller ensures `p` points to a valid `SiftF2Pull` and `off` matches C layout.
    unsafe { p.cast::<u8>().add(off).cast::<T>() }
}

#[inline]
pub(crate) unsafe fn pull_spec<'a>(p: *const c_void) -> &'a CSiftF2PullSpec {
    // SAFETY: `p` is a valid `SiftF2Pull` outliving `'a`; `spec` sits at `OFF_SPEC`.
    unsafe { &*p.cast::<u8>().add(OFF_SPEC).cast::<CSiftF2PullSpec>() }
}

#[inline]
pub(crate) unsafe fn pull_spec_mut_ptr(p: *mut c_void) -> *mut CSiftF2PullSpec {
    // SAFETY: `p` is a valid `SiftF2Pull`; `spec` sits at `OFF_SPEC`.
    unsafe { p.cast::<u8>().add(OFF_SPEC).cast::<CSiftF2PullSpec>() }
}

#[inline]
pub(crate) unsafe fn pull_stat_add(p: *mut c_void, stat_off: usize, delta: i64) {
    // SAFETY: `OFF_STATS + stat_off` is an `int64` field in `SiftF2PullStats`.
    unsafe {
        let slot = pull_field_mut::<i64>(p, OFF_STATS + stat_off);
        *slot += delta;
    }
}

pub(crate) const fn vec_cell_size(t: u32) -> usize {
    pull_vec_cell_size(t)
}

#[inline]
pub(crate) fn make_strview(ptr_bytes: *const c_char, len: u32) -> CSiftStrView {
    let mut sv = CSiftStrView {
        len,
        prefix: [0; 4],
        u: CSiftStrViewTail { offset: 0 },
    };
    if len == 0 || ptr_bytes.is_null() {
        return sv;
    }
    let ulen = len as usize;
    if ulen <= 12 {
        let dst = ptr::addr_of_mut!(sv.prefix).cast::<u8>();
        // SAFETY: `ptr_bytes` is valid for `ulen` bytes; `prefix` + `u.tail` is 12 contiguous bytes.
        unsafe { ptr::copy_nonoverlapping(ptr_bytes.cast::<u8>(), dst, ulen) };
    } else {
        // SAFETY: copies first 4 bytes into `sv.prefix`.
        unsafe { ptr::copy_nonoverlapping(ptr_bytes.cast::<u8>(), sv.prefix.as_mut_ptr(), 4) };
        sv.u = CSiftStrViewTail { ptr: ptr_bytes };
    }
    sv
}

#[inline]
fn bool_text(b: i64) -> CSiftStrView {
    if b != 0 {
        make_strview(c"true".as_ptr(), 4)
    } else {
        make_strview(c"false".as_ptr(), 5)
    }
}

use crate::f2_source::pg_leaf::{
    sift_f2as_pg_gran_exc_payload, sift_f2as_pg_gran_read, sift_f2as_pg_vec_cursor_decode,
    sift_f2as_pg_vec_cursor_key_present, sift_f2as_pg_vec_cursor_open,
};
use crate::f2_source::sink_ext_core::pull_unholdable_impl;
use crate::f2_source::sink_ext_patch::{
    pull_patch_col, pull_patch_mask, rowbuf_key_present, rowbuf_payload,
};
use crate::f2d_storage_ffi::abi_structs::CSiftRowBuf;

const OFF_CUR_DICT_GCX_GEN: usize = 160;

#[inline]
unsafe fn rowbuf_cell_direct(rb: *const CSiftRowBuf, c: c_int, r: u32) -> CSiftCell {
    let b = unsafe { &*rb };
    let cu = c as usize;
    let ru = r as usize;
    let isnull = unsafe { *(*b.isnull.add(cu)).add(ru) };
    let tag = if !b.tag.is_null() && !unsafe { (*b.tag.add(cu)).is_null() } {
        unsafe { *(*b.tag.add(cu)).add(ru) }
    } else {
        0
    };
    let mut out = CSiftCell {
        isnull,
        tag,
        i: 0,
        f: 0.0,
        s: ptr::null(),
        slen: 0,
        xp: ptr::null(),
        xplen: 0,
    };
    if !isnull {
        let kind = unsafe { *b.kinds.add(cu) as u32 };
        if kind == SIFT_CELL_INT {
            out.i = unsafe { *(*b.i.add(cu)).add(ru) };
        } else if kind == SIFT_CELL_F8 {
            out.f = unsafe { *(*b.f.add(cu)).add(ru) };
        } else {
            out.s = unsafe { *(*b.s.add(cu)).add(ru) };
            out.slen = unsafe { *(*b.slen.add(cu)).add(ru) };
        }
    }
    out
}

/// Direct export of `sift_f2_pull_jtype_view` (`ext_table.c`).
///
/// # Safety
/// `ok` must be a valid writable pointer.
pub unsafe extern "C" fn sift_f2_pull_jtype_view(
    tag: u8,
    isnull: bool,
    jbase: u8,
    ok: *mut bool,
) -> CSiftStrView {
    if let Some(name) = jtype_name(tag, isnull, jbase, SIFT_COLTAG_NUMBER, SIFT_COLTAG_BOOLEAN) {
        if !ok.is_null() {
            // SAFETY: `ok` is non-null.
            unsafe { *ok = true };
        }
        make_strview(name.as_ptr().cast::<c_char>(), name.len() as u32)
    } else {
        if !ok.is_null() {
            // SAFETY: `ok` is non-null.
            unsafe { *ok = false };
        }
        CSiftStrView {
            len: 0,
            prefix: [0; 4],
            u: CSiftStrViewTail { offset: 0 },
        }
    }
}

/// Direct export of `sift_f2_pull_jtype_raw` (`ext_table.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2Pull *`.
pub unsafe fn sift_f2_pull_jtype_raw(p: *const c_void, leaf: c_int) -> u32 {
    if p.is_null() || leaf < 0 {
        return SVEC_STRVIEW;
    }
    // SAFETY: reads `p->kinds[leaf]`.
    let kinds = unsafe { pull_field::<*const u32>(p, OFF_KINDS) };
    // SAFETY: `leaf` indexes `kinds`.
    let k = unsafe { *kinds.add(leaf as usize) };
    if k == SIFT_CELL_F8 {
        SVEC_F64
    } else if k == SIFT_CELL_INT {
        SVEC_I64
    } else {
        SVEC_STRVIEW
    }
}

/// Direct export of `sift_f2_pull_fill_jtype` (`ext_table.c`).
///
/// # Safety
/// `p` and `tags` must be valid pointers.
pub unsafe fn sift_f2_pull_fill_jtype(
    p: *mut c_void,
    i: c_int,
    tags: *const u8,
    off: u16,
    cnt: u16,
) {
    if p.is_null() || tags.is_null() {
        return;
    }
    let idx = i as usize;
    // SAFETY: reads `p->vec[i]`, `p->valid[i]`, `p->spec.col[i]`.
    let vec_arr = unsafe { pull_field::<*mut CSiftVec>(p, OFF_VEC) };
    // SAFETY: `idx` indexes `vec_arr`.
    let v = unsafe { &mut *vec_arr.add(idx) };
    // SAFETY: reads `p->valid[i]`.
    let valid_arr = unsafe { pull_field::<*mut *mut u64>(p, OFF_VALID) };
    // SAFETY: `idx` indexes `valid_arr`.
    let p_valid = unsafe { *valid_arr.add(idx) };
    // SAFETY: reads `p->spec.col[i].jbase`.
    let spec = unsafe { pull_spec(p) };
    // SAFETY: `idx` indexes `spec.col`.
    let jbase = unsafe { (*spec.col.add(idx)).jbase };

    let mut valid = [0u64; VEC_WORDS];
    // SAFETY: `tags` covers `off + cnt` bytes, `v.valid` covers `VEC_WORDS` when `!v.all_valid`,
    // and `v.data` covers `cnt` writable `CSiftStrView` entries.
    let (tags_sl, src_valid_sl, dst_sl) = unsafe {
        (
            crate::f2e_f2agg_ffi::slice_from_raw_opt(tags, usize::from(off) + usize::from(cnt)),
            if v.all_valid {
                &[][..]
            } else {
                crate::f2e_f2agg_ffi::slice_from_raw_opt(v.valid.cast_const(), VEC_WORDS)
            },
            crate::f2e_f2agg_ffi::slice_from_raw_mut_opt(
                v.data.cast::<CSiftStrView>(),
                usize::from(cnt),
            ),
        )
    };
    let all = fill_jtype_slice(
        tags_sl,
        src_valid_sl,
        v.all_valid,
        off,
        cnt,
        jbase,
        &mut valid,
        |j, name| {
            dst_sl[j] = match name {
                Some(nm) => make_strview(nm.as_ptr().cast::<c_char>(), nm.len() as u32),
                None => CSiftStrView {
                    len: 0,
                    prefix: [0; 4],
                    u: CSiftStrViewTail { offset: 0 },
                },
            };
        },
    );
    // SAFETY: copies `VEC_WORDS` u64s into `p->valid[i]`.
    unsafe { ptr::copy_nonoverlapping(valid.as_ptr(), p_valid, VEC_WORDS) };
    v.r#type = SVEC_STRVIEW;
    v.dict = ptr::null();
    v.valid = if all { ptr::null_mut() } else { p_valid };
    v.all_valid = all;
    v.len = cnt;
    v.dense = true;
    v.sel = ptr::null_mut();
}

/// Internal Rust helper replacing `sift_f2_pull_put_cell` (`ext_slice.c`).
///
/// # Safety
/// `p`, `data`, and `c` must be valid pointers.
pub(crate) unsafe fn pull_put_cell_impl(
    p: *mut c_void,
    vtype: u32,
    data: *mut c_void,
    j: u32,
    c: *const CSiftCell,
    bools: bool,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `c` is valid.
    let cell = unsafe { &*c };
    let iv = if cell.isnull { 0 } else { cell.i };
    let idx = j as usize;
    match vtype {
        SVEC_BOOL => {
            unsafe { *data.cast::<u8>().add(idx) = u8::from(iv != 0) };
        }
        SVEC_I32 => {
            unsafe { *data.cast::<i32>().add(idx) = iv as i32 };
        }
        SVEC_I64 | SVEC_NUM64 => {
            unsafe { *data.cast::<i64>().add(idx) = iv };
        }
        SVEC_F64 => {
            unsafe { *data.cast::<f64>().add(idx) = if cell.isnull { 0.0 } else { cell.f } };
        }
        SVEC_STRVIEW => {
            let sv = if cell.isnull {
                CSiftStrView {
                    len: 0,
                    prefix: [0; 4],
                    u: CSiftStrViewTail { offset: 0 },
                }
            } else if bools {
                bool_text(iv)
            } else {
                make_strview(cell.s, cell.slen)
            };
            unsafe { *data.cast::<CSiftStrView>().add(idx) = sv };
        }
        _ => {
            unsafe { pull_unholdable_impl(p, err) };
        }
    }
}

pub(crate) unsafe fn granule_tags(p: *mut c_void, i: c_int, err: *mut SiftErrBuf) -> *const u8 {
    let idx = i as usize;
    // SAFETY: reads `p->xtag[i]`.
    let xtag_arr = unsafe { pull_field::<*mut *mut u8>(p, OFF_XTAG) };
    // SAFETY: `idx` indexes `xtag_arr`.
    let slot = unsafe { &mut *xtag_arr.add(idx) };
    if slot.is_null() {
        // SAFETY: reads `p->gcx` and `p->n`.
        let gcx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_GCX) };
        // SAFETY: reads `p->n`.
        let n = unsafe { pull_field::<u32>(p, OFF_N) }.max(1) as usize;
        // SAFETY: allocates tag array in `p->gcx`.
        let buf = unsafe { host_alloc_in(gcx, n, 1, false) }.cast::<u8>();
        if buf.is_null() {
            return ptr::null();
        }
        // SAFETY: reads `p->spec.col[i].leaf`.
        let spec = unsafe { pull_spec(p) };
        // SAFETY: `idx` indexes `spec.col`.
        let leaf = unsafe { (*spec.col.add(idx)).leaf };
        // SAFETY: guarded granule tag reader.
        let gv = unsafe { p.cast::<u8>().add(OFF_GV).cast::<c_void>() };
        unsafe { sift_f2as_pg_gran_read(gv, leaf, 2, buf.cast(), ptr::null_mut(), 0, err) };
        if err_failed(err) {
            return ptr::null();
        }
        *slot = buf;
    }
    *slot
}

unsafe fn granule_nans(p: *mut c_void, i: c_int, off: u16, cnt: u16, err: *mut SiftErrBuf) {
    let idx = i as usize;
    // SAFETY: resets NaN bitmap for column `i`.
    unsafe { sift_f2_pull_nan_reset(p, i) };
    // SAFETY: reads `p->nan[i]` and `p->vec[i]`.
    let nan_arr = unsafe { pull_field::<*mut *mut u64>(p, OFF_NAN) };
    // SAFETY: `idx` indexes `nan_arr`.
    let has_nan = unsafe { !(*nan_arr.add(idx)).is_null() };
    // SAFETY: reads `p->vec[i]`.
    let vec_arr = unsafe { pull_field::<*mut CSiftVec>(p, OFF_VEC) };
    // SAFETY: `idx` indexes `vec_arr`.
    let v = unsafe { &*vec_arr.add(idx) };
    if !has_nan || v.all_valid {
        return;
    }
    // SAFETY: fetches granule tags once per granule.
    let tags = unsafe { granule_tags(p, i, err) };
    if err_failed(err) || tags.is_null() {
        return;
    }
    for j in 0..u32::from(cnt) {
        let ju = j as usize;
        // SAFETY: `ju >> 6 < VEC_WORDS` within `v.valid`.
        let valid_bit = unsafe { (*v.valid.add(ju >> 6) >> (ju & 63)) & 1 };
        if valid_bit == 0 {
            // SAFETY: `off + j` indexes `tags`.
            let tag = unsafe { *tags.add(usize::from(off) + ju) };
            // SAFETY: sets NaN bit when `tag == SIFT_COLTAG_UNSURE`.
            unsafe { sift_f2_pull_put_nan(p, i, j, true, tag) };
        }
    }
}

unsafe fn fill_slab_col(p: *mut c_void, i: c_int, off: u16, cnt: u16, err: *mut SiftErrBuf) {
    let idx = i as usize;
    // SAFETY: reads `p->spec.col[i]`, `p->vec[i]`, `p->valid[i]`, `p->bools[i]`, `p->rb`.
    let spec = unsafe { pull_spec(p) };
    // SAFETY: `idx` indexes `spec.col`.
    let col_spec = unsafe { *spec.col.add(idx) };
    // SAFETY: reads `p->vec[i]`.
    let vec_arr = unsafe { pull_field::<*mut CSiftVec>(p, OFF_VEC) };
    // SAFETY: `idx` indexes `vec_arr`.
    let v = unsafe { &mut *vec_arr.add(idx) };
    // SAFETY: reads `p->valid[i]`.
    let valid_arr = unsafe { pull_field::<*mut *mut u64>(p, OFF_VALID) };
    // SAFETY: `idx` indexes `valid_arr`.
    let p_valid = unsafe { *valid_arr.add(idx) };
    // SAFETY: reads `p->bools[i]`.
    let bools_arr = unsafe { pull_field::<*mut *mut i64>(p, OFF_BOOLS) };
    // SAFETY: `idx` indexes `bools_arr`.
    let is_bools = unsafe { !(*bools_arr.add(idx)).is_null() };
    // SAFETY: reads `p->rb`.
    let rb = unsafe { pull_field::<*const CSiftRowBuf>(p, OFF_RB) };

    // SAFETY: clears `p->valid[i]` and resets NaN bitmap.
    unsafe {
        ptr::write_bytes(p_valid, 0, VEC_WORDS);
        sift_f2_pull_nan_reset(p, i);
    }
    let mut nulls = false;
    for j in 0..u32::from(cnt) {
        let cell = unsafe { rowbuf_cell_direct(rb, col_spec.leaf, u32::from(off) + j) };
        let ju = j as usize;
        if col_spec.jtype {
            let mut ok = false;
            // SAFETY: computes JSON type name view.
            let sv =
                unsafe { sift_f2_pull_jtype_view(cell.tag, cell.isnull, col_spec.jbase, &mut ok) };
            // SAFETY: writes `CSiftStrView` at `j`.
            unsafe { *v.data.cast::<CSiftStrView>().add(ju) = sv };
            if ok {
                // SAFETY: sets valid bit `j`.
                unsafe { *p_valid.add(ju >> 6) |= 1u64 << (ju & 63) };
            } else {
                nulls = true;
            }
            continue;
        }
        if !cell.isnull {
            // SAFETY: sets valid bit `j`.
            unsafe { *p_valid.add(ju >> 6) |= 1u64 << (ju & 63) };
        } else {
            nulls = true;
        }
        // SAFETY: writes typed cell value.
        unsafe { pull_put_cell_impl(p, v.r#type, v.data, j, &cell, is_bools, err) };
        if err_failed(err) {
            return;
        }
        // SAFETY: records NaN flag if applicable.
        unsafe { sift_f2_pull_put_nan(p, i, j, cell.isnull, cell.tag) };
    }
    v.valid = if nulls { p_valid } else { ptr::null_mut() };
    v.all_valid = !nulls;
    v.len = cnt;
    v.dense = true;
    v.sel = ptr::null_mut();
}

/// Internal Rust helper replacing `sift_f2_pull_index_fill_slice` (`ext_slice.c`).
///
/// # Safety
/// `p` must be a valid `SiftF2Pull *`.
pub(crate) unsafe fn pull_index_fill_slice_impl(
    p: *mut c_void,
    off: u16,
    cnt: u16,
    err: *mut SiftErrBuf,
) {
    let spec = unsafe { pull_spec(p) };
    let is_slab = unsafe { pull_field::<bool>(p, OFF_IS_SLAB) };
    let vec_arr = unsafe { pull_field::<*mut CSiftVec>(p, OFF_VEC) };
    let valid_arr = unsafe { pull_field::<*mut *mut u64>(p, OFF_VALID) };
    let cur_arr = unsafe { pull_field::<*mut u8>(p, OFF_CUR) };
    let cur_on = unsafe { pull_field::<*mut bool>(p, OFF_CUR_ON) };
    let bools_arr = unsafe { pull_field::<*mut *mut i64>(p, OFF_BOOLS) };
    let masks_arr = unsafe { pull_field::<*mut CSiftVexprMaskIn>(p, OFF_MASKS) };
    let mbits_arr = unsafe { pull_field::<*mut *mut u64>(p, OFF_MBITS) };
    let mcur_arr = unsafe { pull_field::<*mut u8>(p, OFF_MCUR) };
    let mcur_on = unsafe { pull_field::<*mut bool>(p, OFF_MCUR_ON) };
    let rb = unsafe { pull_field::<*const CSiftRowBuf>(p, OFF_RB) };
    let gv = unsafe { p.cast::<u8>().add(OFF_GV).cast::<c_void>() };
    let gcx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_GCX) };
    let gcx_gen = unsafe { pull_field::<u64>(p, OFF_GCX_GEN) };

    for i in 0..spec.ncols.max(0) {
        if is_slab {
            unsafe { fill_slab_col(p, i, off, cnt, err) };
            if err_failed(err) {
                return;
            }
            continue;
        }
        let idx = i as usize;
        let col_spec = unsafe { *spec.col.add(idx) };
        let v = unsafe { &mut *vec_arr.add(idx) };
        v.valid = unsafe { *valid_arr.add(idx) };
        let bool_buf = unsafe { *bools_arr.add(idx) };
        let cur_ptr = unsafe {
            cur_arr
                .add(idx * SIFT_GRAN_VEC_CURSOR_SIZE)
                .cast::<c_void>()
        };
        if unsafe { !*cur_on.add(idx) } {
            let ct = if col_spec.jtype {
                unsafe { sift_f2_pull_jtype_raw(p, col_spec.leaf) }
            } else if !bool_buf.is_null() {
                SVEC_I64
            } else {
                v.r#type
            };
            unsafe {
                sift_f2as_pg_vec_cursor_open(gv, gcx, col_spec.leaf, ct, cur_ptr, false, err);
            }
            if err_failed(err) {
                return;
            }
            unsafe { *cur_on.add(idx) = true };
        }
        let mut has_exc = false;
        let mut decode_into = |dst: *mut CSiftVec| -> bool {
            unsafe {
                sift_f2as_pg_vec_cursor_decode(
                    cur_ptr,
                    u32::from(off),
                    cnt,
                    dst,
                    ptr::null_mut(),
                    &mut has_exc,
                    err,
                );
                *cur_ptr.cast::<u8>().add(OFF_CUR_DICT_GCX_GEN).cast::<u64>() = gcx_gen;
            }
            !err_failed(err)
        };
        if col_spec.jtype {
            let mut b = *v;
            b.r#type = unsafe { sift_f2_pull_jtype_raw(p, col_spec.leaf) };
            if !decode_into(&mut b) {
                return;
            }
            v.valid = b.valid;
            v.all_valid = b.all_valid;
            has_exc = false;
        } else if bool_buf.is_null() {
            if !decode_into(v) {
                return;
            }
        } else {
            let mut b = *v;
            b.r#type = SVEC_I64;
            b.data = bool_buf.cast::<c_void>();
            if !decode_into(&mut b) {
                return;
            }
            let sv_out = v.data.cast::<CSiftStrView>();
            for j in 0..usize::from(cnt) {
                let valid_j = b.all_valid || {
                    let w = unsafe { *b.valid.add(j >> 6) };
                    ((w >> (j & 63)) & 1) != 0
                };
                let sv = if valid_j {
                    bool_text(unsafe { *bool_buf.add(j) })
                } else {
                    CSiftStrView {
                        len: 0,
                        prefix: [0; 4],
                        u: CSiftStrViewTail { offset: 0 },
                    }
                };
                unsafe { *sv_out.add(j) = sv };
            }
            unsafe { ptr::write_bytes(sv_out.add(usize::from(cnt)).cast::<u8>(), 0, VEC_PAD) };
            b.r#type = v.r#type;
            b.data = v.data;
            *v = b;
        }
        if has_exc {
            unsafe { pull_unholdable_impl(p, err) };
            if err_failed(err) {
                return;
            }
        }
        unsafe { granule_nans(p, i, off, cnt, err) };
        if err_failed(err) {
            return;
        }
        unsafe { pull_patch_col(p, i, off, cnt, err) };
        if err_failed(err) {
            return;
        }
        if col_spec.jtype {
            let tags = unsafe { granule_tags(p, i, err) };
            if err_failed(err) || tags.is_null() {
                return;
            }
            unsafe { sift_f2_pull_fill_jtype(p, i, tags, off, cnt) };
        }
    }

    for m in 0..spec.nmasks.max(0) {
        let midx = m as usize;
        let mb = unsafe { *mbits_arr.add(midx) };
        let leaf = unsafe { (*spec.mask.add(midx)).leaf };
        if is_slab {
            unsafe { ptr::write_bytes(mb, 0, VEC_WORDS) };
            for j in 0..u32::from(cnt) {
                if unsafe { rowbuf_key_present(rb, leaf, u32::from(off) + j) } {
                    let ju = j as usize;
                    unsafe { *mb.add(ju >> 6) |= 1u64 << (ju & 63) };
                }
            }
        } else {
            let mcur_ptr = unsafe {
                mcur_arr
                    .add(midx * SIFT_GRAN_VEC_CURSOR_SIZE)
                    .cast::<c_void>()
            };
            if unsafe { !*mcur_on.add(midx) } {
                unsafe {
                    sift_f2as_pg_vec_cursor_open(gv, gcx, leaf, 0, mcur_ptr, true, err);
                }
                if err_failed(err) {
                    return;
                }
                unsafe { *mcur_on.add(midx) = true };
            }
            unsafe {
                sift_f2as_pg_vec_cursor_key_present(mcur_ptr, off, cnt, mb, err);
                if err_failed(err) {
                    return;
                }
                pull_patch_mask(p, m, off, cnt, err);
                if err_failed(err) {
                    return;
                }
            }
        }
        unsafe {
            *masks_arr.add(midx) = CSiftVexprMaskIn {
                bits: mb,
                valid: ptr::null(),
            };
        }
    }
}

/// Internal Rust helper replacing `sift_f2_pull_index_payload` (`ext_slice.c`).
///
/// # Safety
/// `p` and `len` must be valid pointers.
pub(crate) unsafe fn pull_index_payload_impl(
    p: *mut c_void,
    i: c_int,
    at: u32,
    len: *mut u32,
    err: *mut SiftErrBuf,
) -> *const c_char {
    let idx = i as usize;
    let spec = unsafe { pull_spec(p) };
    let leaf = unsafe { (*spec.col.add(idx)).leaf };
    let is_slab = unsafe { pull_field::<bool>(p, OFF_IS_SLAB) };
    if is_slab {
        let rb = unsafe { pull_field::<*const CSiftRowBuf>(p, OFF_RB) };
        return unsafe { rowbuf_payload(rb, leaf, at, len) };
    }
    let tags = unsafe { granule_tags(p, i, err) };
    if err_failed(err) || tags.is_null() {
        return ptr::null();
    }
    let tag = unsafe { *tags.add(at as usize) };
    if !pull_holds_payload(tag, SIFT_COLTAG_STRING, SIFT_COLTAG_ARRAY) {
        return ptr::null();
    }
    let gv = unsafe { p.cast::<u8>().add(OFF_GV).cast::<c_void>() };
    let gcx = unsafe { pull_field::<*mut HostMemCtx>(p, OFF_GCX) };
    unsafe { sift_f2as_pg_gran_exc_payload(gv, gcx, leaf, at as c_int, len, err) }
}
