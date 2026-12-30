use crate::common::host_alloc_in;
use crate::source::small::{CSiftF2ExtBatch, CSiftVexprMaskIn};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_f2_agg::scan::{
    SIFT_COLTAG_ARRAY, SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_NUMBER, SIFT_COLTAG_STRING,
    fill_jtype_slice, jtype_name, pull_holds_payload, pull_vec_cell_size,
};
use sift_pg_agg_exec::f2_bridge_stream::{sift_f2_pull_nan_reset, sift_f2_pull_put_nan};
use sift_pg_agg_exec::f2_proj::{CSiftCell, SIFT_CELL_F8, SIFT_CELL_INT};
use sift_pg_agg_exec::{
    CSiftGranuleDict, CSiftStrView, CSiftStrViewTail, CSiftVec, SVEC_BOOL, SVEC_F64, SVEC_I32,
    SVEC_I64, SVEC_NUM64, SVEC_STRVIEW,
};
pub use sift_pg_f2_storage::consts::SIFT_F2_PULL_MAX_CHILD;
use sift_vec::{VEC_PAD, VEC_WORDS};
pub const SIFT_F2_PULL_SIZE: usize = 6048;
pub const SIFT_GRAN_VEC_CURSOR_SIZE: usize = 272;
pub use crate::consts::SIFT_CDCOL_GROUP_REPLACE;
pub(crate) use sift_pg_base::abi::SIFT_CDCOL_IS_NULL;
pub use sift_pg_f2_storage::consts::{SIFT_MASK_ALL_ONE, SIFT_MASK_BITS};
pub use sift_pg_f2_storage::storage::abi::consts::SIFT_CDCOL_HAS_TAG;
pub const OFF_INDEX: usize = 0;
pub const OFF_HOST: usize = 8;
pub const OFF_TBL: usize = 16;
pub const OFF_KINDS: usize = 24;
pub const OFF_KEY_LEAF: usize = 32;
pub const OFF_SNAP: usize = 40;
pub const OFF_XC: usize = 48;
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
pub const STAT_PARTITIONS_SKIPPED: usize = 0;
pub const STAT_PARTS_SKIPPED: usize = 8;
pub const STAT_CACHE: usize = 32;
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
use crate::common::err_failed;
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
pub use sift_pg_f2_storage::host::{CSiftF2ElemStream, CSiftF2PullGroup};
pub use sift_pg_f2_storage::storage::part::pull_prune::abi::CSiftF2PullSpec;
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
pub use sift_pg_base::abi::sift_types::CSiftColDeltaPatch;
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
    unsafe { ptr::read(p.byte_add(off).cast::<T>()) }
}
#[inline]
pub(crate) unsafe fn pull_field_mut<T>(p: *mut c_void, off: usize) -> *mut T {
    unsafe { p.byte_add(off).cast::<T>() }
}
#[inline]
pub(crate) unsafe fn pull_spec<'a>(p: *const c_void) -> &'a CSiftF2PullSpec {
    unsafe { &*p.byte_add(OFF_SPEC).cast::<CSiftF2PullSpec>() }
}
#[inline]
pub(crate) unsafe fn pull_spec_mut_ptr(p: *mut c_void) -> *mut CSiftF2PullSpec {
    unsafe { p.byte_add(OFF_SPEC).cast::<CSiftF2PullSpec>() }
}
#[inline]
pub(crate) unsafe fn pull_stat_add(p: *mut c_void, stat_off: usize, delta: i64) {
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
    sift_pg_f2_scope::shared::make_str_view(ptr_bytes.cast(), len)
}
#[inline]
fn bool_text(b: i64) -> CSiftStrView {
    if b != 0 {
        make_strview(c"true".as_ptr(), 4)
    } else {
        make_strview(c"false".as_ptr(), 5)
    }
}
use crate::leaf::pg::{
    sift_f2as_pg_gran_exc_payload, sift_f2as_pg_gran_read, sift_f2as_pg_vec_cursor_decode,
    sift_f2as_pg_vec_cursor_key_present, sift_f2as_pg_vec_cursor_open,
};
use crate::sink::core::pull_unholdable_impl;
use crate::sink::patch::{pull_patch_col, pull_patch_mask, rowbuf_key_present, rowbuf_payload};
use sift_pg_f2_storage::storage::abi::structs::CSiftRowBuf;
const OFF_CUR_DICT_GCX_GEN: usize = 160;
#[inline]
unsafe fn rowbuf_cell_direct(b: &CSiftRowBuf, c: c_int, r: u32) -> CSiftCell {
    unsafe {
        let (cu, ru) = (c as usize, r as usize);
        let isnull = *(*b.isnull.add(cu)).add(ru);
        let tag = if !b.tag.is_null() && !((*b.tag.add(cu)).is_null()) {
            *(*b.tag.add(cu)).add(ru)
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
            let kind = *b.kinds.add(cu) as u32;
            if kind == SIFT_CELL_INT {
                out.i = *(*b.i.add(cu)).add(ru);
            } else if kind == SIFT_CELL_F8 {
                out.f = *(*b.f.add(cu)).add(ru);
            } else {
                out.s = *(*b.s.add(cu)).add(ru);
                out.slen = *(*b.slen.add(cu)).add(ru);
            }
        }
        out
    }
}
pub fn sift_f2_pull_jtype_view(tag: u8, isnull: bool, jbase: u8, ok: &mut bool) -> CSiftStrView {
    if let Some(name) = jtype_name(tag, isnull, jbase, SIFT_COLTAG_NUMBER, SIFT_COLTAG_BOOLEAN) {
        *ok = true;
        make_strview(name.as_ptr().cast::<c_char>(), name.len() as u32)
    } else {
        *ok = false;
        CSiftStrView {
            len: 0,
            prefix: [0; 4],
            u: CSiftStrViewTail { offset: 0 },
        }
    }
}
pub unsafe fn sift_f2_pull_jtype_raw(p: *const c_void, leaf: c_int) -> u32 {
    unsafe {
        if p.is_null() || leaf < 0 {
            return SVEC_STRVIEW;
        }
        let kinds = pull_field::<*const u32>(p, OFF_KINDS);
        let k = *kinds.add(leaf as usize);
        if k == SIFT_CELL_F8 {
            SVEC_F64
        } else if k == SIFT_CELL_INT {
            SVEC_I64
        } else {
            SVEC_STRVIEW
        }
    }
}
pub unsafe fn sift_f2_pull_fill_jtype(
    p: *mut c_void,
    i: c_int,
    tags: *const u8,
    off: u16,
    cnt: u16,
) {
    unsafe {
        if p.is_null() || tags.is_null() {
            return;
        }
        let idx = i as usize;
        let vec_arr = pull_field::<*mut CSiftVec>(p, OFF_VEC);
        let (v, valid_arr) = (
            &mut *vec_arr.add(idx),
            pull_field::<*mut *mut u64>(p, OFF_VALID),
        );
        let p_valid = *valid_arr.add(idx);
        let spec = pull_spec(p);
        let jbase = (*spec.col.add(idx)).jbase;
        let mut valid = [0u64; VEC_WORDS];
        let (tags_sl, src_valid_sl, dst_sl) = (
            crate::common::slice_from_raw_opt(tags, usize::from(off) + usize::from(cnt)),
            if v.all_valid {
                &[][..]
            } else {
                crate::common::slice_from_raw_opt(v.valid.cast_const(), VEC_WORDS)
            },
            crate::common::slice_from_raw_mut_opt(v.data.cast::<CSiftStrView>(), usize::from(cnt)),
        );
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
        sift_pg_base::guard::copy_opt(valid.as_ptr(), p_valid, VEC_WORDS);
        v.r#type = SVEC_STRVIEW;
        v.dict = ptr::null();
        v.valid = if all { ptr::null_mut() } else { p_valid };
        v.all_valid = all;
        v.len = cnt;
        v.dense = true;
        v.sel = ptr::null_mut();
    }
}
pub(crate) unsafe fn pull_put_cell_impl(
    p: *mut c_void,
    vtype: u32,
    data: *mut u8,
    j: u32,
    c: *const CSiftCell,
    bools: bool,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let cell = &*c;
        let iv = if cell.isnull { 0 } else { cell.i };
        let idx = j as usize;
        match vtype {
            SVEC_BOOL => {
                *data.cast::<u8>().add(idx) = u8::from(iv != 0);
            }
            SVEC_I32 => {
                core::ptr::write_unaligned(data.cast::<i32>().add(idx), iv as i32);
            }
            SVEC_I64 | SVEC_NUM64 => {
                core::ptr::write_unaligned(data.cast::<i64>().add(idx), iv);
            }
            SVEC_F64 => {
                core::ptr::write_unaligned(
                    data.cast::<f64>().add(idx),
                    if cell.isnull { 0.0 } else { cell.f },
                );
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
                *data.cast::<CSiftStrView>().add(idx) = sv;
            }
            _ => {
                pull_unholdable_impl(p, err);
            }
        }
    }
}
pub(crate) unsafe fn granule_tags(p: *mut c_void, i: c_int, err: *mut SiftErrBuf) -> *const u8 {
    unsafe {
        let idx = i as usize;
        let xtag_arr = pull_field::<*mut *mut u8>(p, OFF_XTAG);
        let slot = &mut *xtag_arr.add(idx);
        if slot.is_null() {
            let gcx = pull_field::<*mut HostMemCtx>(p, OFF_GCX);
            let n = (pull_field::<u32>(p, OFF_N)).max(1) as usize;
            let buf = host_alloc_in(gcx, n, 1, false).cast::<u8>();
            if buf.is_null() {
                return ptr::null();
            }
            let spec = pull_spec(p);
            let (leaf, gv) = ((*spec.col.add(idx)).leaf, p.byte_add(OFF_GV));
            sift_f2as_pg_gran_read(gv, leaf, 2, buf.cast(), ptr::null_mut(), 0, err);
            return_on_error!(err, ptr::null());
            *slot = buf;
        }
        *slot
    }
}
unsafe fn granule_nans(p: *mut c_void, i: c_int, off: u16, cnt: u16, err: *mut SiftErrBuf) {
    unsafe {
        let idx = i as usize;
        sift_f2_pull_nan_reset(p, i);
        let nan_arr = pull_field::<*mut *mut u64>(p, OFF_NAN);
        let has_nan = !(*nan_arr.add(idx)).is_null();
        let vec_arr = pull_field::<*mut CSiftVec>(p, OFF_VEC);
        let v = &*vec_arr.add(idx);
        if !has_nan || v.all_valid {
            return;
        }
        let tags = granule_tags(p, i, err);
        if err_failed(err) || tags.is_null() {
            return;
        }
        for j in 0..u32::from(cnt) {
            let ju = j as usize;
            let valid_bit = (*v.valid.add(ju >> 6) >> (ju & 63)) & 1;
            if valid_bit == 0 {
                let tag = *tags.add(usize::from(off) + ju);
                sift_f2_pull_put_nan(p.cast(), i, j, true, tag);
            }
        }
    }
}
unsafe fn fill_slab_col(p: *mut c_void, i: c_int, off: u16, cnt: u16, err: *mut SiftErrBuf) {
    unsafe {
        let idx = i as usize;
        let spec = pull_spec(p);
        let (col_spec, vec_arr) = (*spec.col.add(idx), pull_field::<*mut CSiftVec>(p, OFF_VEC));
        let (v, valid_arr) = (
            &mut *vec_arr.add(idx),
            pull_field::<*mut *mut u64>(p, OFF_VALID),
        );
        let (p_valid, bools_arr) = (
            *valid_arr.add(idx),
            pull_field::<*mut *mut i64>(p, OFF_BOOLS),
        );
        let is_bools = !(*bools_arr.add(idx)).is_null();
        let rb = pull_field::<*const CSiftRowBuf>(p, OFF_RB);
        sift_pg_base::guard::opt_slice_mut(p_valid, VEC_WORDS).fill(0);
        sift_f2_pull_nan_reset(p, i);
        let mut nulls = false;
        for j in 0..u32::from(cnt) {
            let cell = rowbuf_cell_direct(&*rb, col_spec.leaf, u32::from(off) + j);
            let ju = j as usize;
            if col_spec.jtype {
                let mut ok = false;
                let sv = sift_f2_pull_jtype_view(cell.tag, cell.isnull, col_spec.jbase, &mut ok);
                *v.data.cast::<CSiftStrView>().add(ju) = sv;
                if ok {
                    *p_valid.add(ju >> 6) |= 1u64 << (ju & 63);
                } else {
                    nulls = true;
                }
                continue;
            }
            if !cell.isnull {
                *p_valid.add(ju >> 6) |= 1u64 << (ju & 63);
            } else {
                nulls = true;
            }
            pull_put_cell_impl(p, v.r#type, v.data, j, &cell, is_bools, err);
            return_on_error!(err);
            sift_f2_pull_put_nan(p.cast(), i, j, cell.isnull, cell.tag);
        }
        v.valid = if nulls { p_valid } else { ptr::null_mut() };
        v.all_valid = !nulls;
        v.len = cnt;
        v.dense = true;
        v.sel = ptr::null_mut();
    }
}
pub(crate) unsafe fn pull_index_fill_slice_impl(
    p: *mut c_void,
    off: u16,
    cnt: u16,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let spec = pull_spec(p);
        let (is_slab, vec_arr, valid_arr, cur_arr) = (
            pull_field::<bool>(p, OFF_IS_SLAB),
            pull_field::<*mut CSiftVec>(p, OFF_VEC),
            pull_field::<*mut *mut u64>(p, OFF_VALID),
            pull_field::<*mut u8>(p, OFF_CUR),
        );
        let (cur_on, bools_arr, masks_arr, mbits_arr) = (
            pull_field::<*mut bool>(p, OFF_CUR_ON),
            pull_field::<*mut *mut i64>(p, OFF_BOOLS),
            pull_field::<*mut CSiftVexprMaskIn>(p, OFF_MASKS),
            pull_field::<*mut *mut u64>(p, OFF_MBITS),
        );
        let (mcur_arr, mcur_on, rb, gv) = (
            pull_field::<*mut u8>(p, OFF_MCUR),
            pull_field::<*mut bool>(p, OFF_MCUR_ON),
            pull_field::<*const CSiftRowBuf>(p, OFF_RB),
            p.byte_add(OFF_GV),
        );
        let (gcx, gcx_gen) = (
            pull_field::<*mut HostMemCtx>(p, OFF_GCX),
            pull_field::<u64>(p, OFF_GCX_GEN),
        );
        for i in 0..spec.ncols.max(0) {
            if is_slab {
                fill_slab_col(p, i, off, cnt, err);
                return_on_error!(err);
                continue;
            }
            let idx = i as usize;
            let (col_spec, v) = (*spec.col.add(idx), &mut *vec_arr.add(idx));
            v.valid = *valid_arr.add(idx);
            let bool_buf = *bools_arr.add(idx);
            let cur_ptr = cur_arr.add(idx * SIFT_GRAN_VEC_CURSOR_SIZE).cast();
            if !*cur_on.add(idx) {
                let ct = if col_spec.jtype {
                    sift_f2_pull_jtype_raw(p, col_spec.leaf)
                } else if !bool_buf.is_null() {
                    SVEC_I64
                } else {
                    v.r#type
                };
                sift_f2as_pg_vec_cursor_open(gv, gcx, col_spec.leaf, ct, cur_ptr, false, err);
                return_on_error!(err);
                *cur_on.add(idx) = true;
            }
            let mut has_exc = false;
            let mut decode_into = |dst: *mut CSiftVec| -> bool {
                sift_f2as_pg_vec_cursor_decode(
                    cur_ptr,
                    u32::from(off),
                    cnt,
                    dst,
                    ptr::null_mut(),
                    &mut has_exc,
                    err,
                );
                core::ptr::write_unaligned(
                    cur_ptr.byte_add(OFF_CUR_DICT_GCX_GEN).cast::<u64>(),
                    gcx_gen,
                );
                !err_failed(err)
            };
            if col_spec.jtype {
                let mut b = *v;
                b.r#type = sift_f2_pull_jtype_raw(p, col_spec.leaf);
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
                b.data = bool_buf.cast();
                if !decode_into(&mut b) {
                    return;
                }
                let sv_out = v.data.cast::<CSiftStrView>();
                for j in 0..usize::from(cnt) {
                    let valid_j = b.all_valid || {
                        let w = *b.valid.add(j >> 6);
                        ((w >> (j & 63)) & 1) != 0
                    };
                    let sv = if valid_j {
                        bool_text(*bool_buf.add(j))
                    } else {
                        CSiftStrView {
                            len: 0,
                            prefix: [0; 4],
                            u: CSiftStrViewTail { offset: 0 },
                        }
                    };
                    *sv_out.add(j) = sv;
                }
                sift_pg_base::guard::opt_slice_mut(
                    sv_out.add(usize::from(cnt)).cast::<u8>(),
                    VEC_PAD,
                )
                .fill(0);
                b.r#type = v.r#type;
                b.data = v.data;
                *v = b;
            }
            if has_exc {
                pull_unholdable_impl(p, err);
                return_on_error!(err);
            }
            granule_nans(p, i, off, cnt, err);
            return_on_error!(err);
            pull_patch_col(p, i, off, cnt, err);
            return_on_error!(err);
            if col_spec.jtype {
                let tags = granule_tags(p, i, err);
                if err_failed(err) || tags.is_null() {
                    return;
                }
                sift_f2_pull_fill_jtype(p, i, tags, off, cnt);
            }
        }
        for m in 0..spec.nmasks.max(0) {
            let midx = m as usize;
            let (mb, leaf) = (*mbits_arr.add(midx), (*spec.mask.add(midx)).leaf);
            if is_slab {
                sift_pg_base::guard::opt_slice_mut(mb, VEC_WORDS).fill(0);
                for j in 0..u32::from(cnt) {
                    if rowbuf_key_present(rb, leaf, u32::from(off) + j) {
                        let ju = j as usize;
                        *mb.add(ju >> 6) |= 1u64 << (ju & 63);
                    }
                }
            } else {
                let mcur_ptr = mcur_arr.add(midx * SIFT_GRAN_VEC_CURSOR_SIZE).cast();
                if !*mcur_on.add(midx) {
                    sift_f2as_pg_vec_cursor_open(gv, gcx, leaf, 0, mcur_ptr, true, err);
                    return_on_error!(err);
                    *mcur_on.add(midx) = true;
                }
                sift_f2as_pg_vec_cursor_key_present(mcur_ptr, off, cnt, mb, err);
                return_on_error!(err);
                pull_patch_mask(p, m, off, cnt, err);
                return_on_error!(err);
            }
            *masks_arr.add(midx) = CSiftVexprMaskIn {
                bits: mb,
                valid: ptr::null(),
            };
        }
    }
}
pub(crate) unsafe fn pull_index_payload_impl(
    p: *mut c_void,
    i: c_int,
    at: u32,
    len: *mut u32,
    err: *mut SiftErrBuf,
) -> *const c_char {
    unsafe {
        let idx = i as usize;
        let spec = pull_spec(p);
        let leaf = (*spec.col.add(idx)).leaf;
        let is_slab = pull_field::<bool>(p, OFF_IS_SLAB);
        if is_slab {
            let rb = pull_field::<*const CSiftRowBuf>(p, OFF_RB);
            return rowbuf_payload(rb, leaf, at, len);
        }
        let tags = granule_tags(p, i, err);
        if err_failed(err) || tags.is_null() {
            return ptr::null();
        }
        let tag = *tags.add(at as usize);
        if !pull_holds_payload(tag, SIFT_COLTAG_STRING, SIFT_COLTAG_ARRAY) {
            return ptr::null();
        }
        let gv = p.byte_add(OFF_GV);
        let gcx = pull_field::<*mut HostMemCtx>(p, OFF_GCX);
        sift_f2as_pg_gran_exc_payload(gv, gcx, leaf, at as i32, len, err)
    }
}
pub(crate) unsafe fn pull_index_tag_impl(
    p: *mut u8,
    i: c_int,
    at: u32,
    err: *mut SiftErrBuf,
) -> u8 {
    unsafe {
        let p = p.cast();
        let idx = i as usize;
        let leaf = (*pull_spec(p).col.add(idx)).leaf;
        if pull_field::<bool>(p, OFF_IS_SLAB) {
            let rb = pull_field::<*const CSiftRowBuf>(p, OFF_RB);
            return rowbuf_cell_direct(&*rb, leaf, at).tag;
        }
        if !pull_field::<*const u8>(p, OFF_GM).is_null() {
            return sift_abi::col::SIFT_COLTAG_UNSURE;
        }
        let tags = granule_tags(p, i, err);
        if err_failed(err) || tags.is_null() {
            return sift_abi::col::SIFT_COLTAG_UNSURE;
        }
        *tags.add(at as usize)
    }
}
