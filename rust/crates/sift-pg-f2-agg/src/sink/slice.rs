use crate::common::{call_eb, host_alloc_in};
pub use crate::consts::SIFT_CDCOL_GROUP_REPLACE;
use crate::source::small::{CSiftF2ExtBatch, CSiftVexprMaskIn};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::HostMemCtx;
pub use sift_abi::ffi::CSiftArrayLayout;
use sift_f2_agg::scan::{
    SIFT_COLTAG_ARRAY, SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_NUMBER, SIFT_COLTAG_STRING, fill_jtype_slice, jtype_name,
    pull_holds_payload, pull_vec_cell_size,
};
pub(crate) use sift_f2_agg::sink_slice_consts::*;
use sift_pg_agg_exec::f2_bridge_stream::{CSiftF2Pull, sift_f2_pull_nan_reset, sift_f2_pull_put_nan};
use sift_pg_agg_exec::f2_proj::{CSiftCell, SIFT_CELL_F8, SIFT_CELL_INT};
use sift_pg_agg_exec::{
    CSiftGranuleDict, CSiftStrView, CSiftStrViewTail, CSiftVec, SVEC_BOOL, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64,
    SVEC_STRVIEW,
};
pub(crate) use sift_pg_base::abi::SIFT_CDCOL_IS_NULL;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub use sift_pg_f2_storage::consts::SIFT_F2_PULL_MAX_CHILD;
pub use sift_pg_f2_storage::consts::{SIFT_MASK_ALL_ONE, SIFT_MASK_BITS};
pub use sift_pg_f2_storage::storage::abi::consts::SIFT_CDCOL_HAS_TAG;
use sift_vec::{VEC_PAD, VEC_WORDS};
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
pub(crate) unsafe fn pf<T: Copy>(p: *const CSiftF2Pull, off: usize) -> T {
    unsafe { pull_field(p.cast(), off) }
}
#[inline]
pub(crate) unsafe fn pf_mut<T>(p: *mut CSiftF2Pull, off: usize) -> *mut T {
    unsafe { pull_field_mut(p.cast(), off) }
}
#[inline]
pub(crate) unsafe fn pspec<'a>(p: *const CSiftF2Pull) -> &'a CSiftF2PullSpec {
    unsafe { pull_spec(p.cast()) }
}
#[inline]
pub(crate) unsafe fn pull_stat_add(p: *mut CSiftF2Pull, stat_off: usize, delta: i64) {
    unsafe {
        let slot = pf_mut::<i64>(p, OFF_STATS + stat_off);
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
    if b != 0 { make_strview(c"true".as_ptr(), 4) } else { make_strview(c"false".as_ptr(), 5) }
}
use crate::leaf::pg::{
    sift_f2as_pg_gran_exc_payload, sift_f2as_pg_gran_read, sift_f2as_pg_vec_cursor_decode,
    sift_f2as_pg_vec_cursor_key_present, sift_f2as_pg_vec_cursor_open,
};
use crate::sink::core::pull_unholdable_impl;
use crate::sink::patch::{pull_patch_col, pull_patch_mask, rowbuf_key_present, rowbuf_payload};
use sift_pg_f2_storage::storage::abi::structs::CSiftRowBuf;
const EMPTY_STRVIEW: CSiftStrView = CSiftStrView { len: 0, prefix: [0; 4], u: CSiftStrViewTail { offset: 0 } };
#[inline]
unsafe fn rowbuf_cell_direct(b: &CSiftRowBuf, c: c_int, r: u32) -> CSiftCell {
    unsafe {
        let (cu, ru) = (c as usize, r as usize);
        let isnull = opt_slice(opt_slice(b.isnull, cu + 1)[cu], ru + 1)[ru];
        let tag =
            opt_slice(b.tag, cu + 1).get(cu).and_then(|&col| opt_slice(col, ru + 1).get(ru).copied()).unwrap_or(0);
        let mut out = CSiftCell { isnull, tag, i: 0, f: 0.0, s: ptr::null(), slen: 0, xp: ptr::null(), xplen: 0 };
        if !isnull {
            match opt_slice(b.kinds, cu + 1)[cu] as u32 {
                SIFT_CELL_INT => out.i = opt_slice(opt_slice(b.i, cu + 1)[cu], ru + 1)[ru],
                SIFT_CELL_F8 => out.f = opt_slice(opt_slice(b.f, cu + 1)[cu], ru + 1)[ru],
                _ => {
                    out.s = opt_slice(opt_slice(b.s, cu + 1)[cu], ru + 1)[ru];
                    out.slen = opt_slice(opt_slice(b.slen, cu + 1)[cu], ru + 1)[ru];
                }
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
        EMPTY_STRVIEW
    }
}
pub unsafe fn sift_f2_pull_jtype_raw(p: *const c_void, leaf: c_int) -> u32 {
    unsafe {
        if p.is_null() || leaf < 0 {
            return SVEC_STRVIEW;
        }
        let kinds = pull_field::<*const u32>(p, OFF_KINDS);
        let k = opt_slice(kinds, (leaf as usize) + 1)[leaf as usize];
        if k == SIFT_CELL_F8 {
            SVEC_F64
        } else if k == SIFT_CELL_INT {
            SVEC_I64
        } else {
            SVEC_STRVIEW
        }
    }
}
pub unsafe fn sift_f2_pull_fill_jtype(p: *mut c_void, i: c_int, tags: *const u8, off: u16, cnt: u16) {
    unsafe {
        if p.is_null() || tags.is_null() {
            return;
        }
        let idx = i as usize;
        let vec_arr = pull_field::<*mut CSiftVec>(p, OFF_VEC);
        let v = &mut opt_slice_mut(vec_arr, idx + 1)[idx];
        let p_valid = opt_slice(pull_field::<*const *mut u64>(p, OFF_VALID), idx + 1)[idx];
        let spec = pull_spec(p);
        let jbase = opt_slice(spec.col, idx + 1)[idx].jbase;
        let mut valid = [0u64; VEC_WORDS];
        let dst_ptr: *mut CSiftStrView = v.data_mut_ptr().cast();
        let (tags_sl, src_valid_sl, dst_sl) = (
            opt_slice(tags, usize::from(off) + usize::from(cnt)),
            if v.all_valid { &[][..] } else { opt_slice(v.valid_mut_ptr().cast_const(), VEC_WORDS) },
            opt_slice_mut(dst_ptr, usize::from(cnt)),
        );
        let all = fill_jtype_slice(tags_sl, src_valid_sl, v.all_valid, off, cnt, jbase, &mut valid, |j, name| {
            dst_sl[j] = match name {
                Some(nm) => make_strview(nm.as_ptr().cast::<c_char>(), nm.len() as u32),
                None => EMPTY_STRVIEW,
            };
        });
        sift_pg_base::guard::copy_opt(valid.as_ptr(), p_valid, VEC_WORDS);
        if let Ok(next) = sift_pg_agg_exec::CSiftVec::from_parts(sift_pg_agg_exec::CSiftVecParts {
            r#type: SVEC_STRVIEW,
            dict: ptr::null(),
            valid: if all { ptr::null_mut() } else { p_valid },
            all_valid: all,
            len: cnt,
            dense: true,
            sel: ptr::null_mut(),
            ..v.parts()
        }) {
            *v = next;
        }
    }
}
pub(crate) unsafe fn pull_put_cell_impl(
    p: *mut CSiftF2Pull,
    vtype: u32,
    data: *mut u8,
    j: u32,
    c: *const CSiftCell,
    bools: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cell = &*c;
        let iv = if cell.isnull { 0 } else { cell.i };
        let idx = j as usize;
        match vtype {
            SVEC_BOOL => {
                opt_slice_mut(data, idx + 1)[idx] = u8::from(iv != 0);
            }
            SVEC_I32 => {
                core::ptr::write_unaligned(data.cast::<i32>().add(idx), iv as i32);
            }
            SVEC_I64 | SVEC_NUM64 => {
                core::ptr::write_unaligned(data.cast::<i64>().add(idx), iv);
            }
            SVEC_F64 => {
                core::ptr::write_unaligned(data.cast::<f64>().add(idx), if cell.isnull { 0.0 } else { cell.f });
            }
            SVEC_STRVIEW => {
                let sv = if cell.isnull {
                    EMPTY_STRVIEW
                } else if bools {
                    bool_text(iv)
                } else {
                    make_strview(cell.s, cell.slen)
                };
                let sv_ptr: *mut MaybeUninit<CSiftStrView> = data.cast();
                opt_slice_mut(sv_ptr, idx + 1)[idx].write(sv);
            }
            _ => {
                pull_unholdable_impl(p.cast())?;
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn granule_tags(p: *mut CSiftF2Pull, i: c_int) -> Result<*const u8, sift_host::SiftError> {
    unsafe {
        let idx = i as usize;
        let slot = &mut opt_slice_mut(pf::<*mut *mut u8>(p, OFF_XTAG), idx + 1)[idx];
        if slot.is_null() {
            let gcx = pf::<*mut HostMemCtx>(p, OFF_GCX);
            let n = pf::<u32>(p, OFF_N).max(1) as usize;
            let buf = host_alloc_in(gcx, n, 1, false);
            if buf.is_null() {
                return Ok(ptr::null());
            }
            let leaf = opt_slice(pspec(p).col, idx + 1)[idx].leaf;
            let gv = p.byte_add(OFF_GV).cast();
            call_eb(|eb| sift_f2as_pg_gran_read(gv, leaf, 2, buf.cast(), ptr::null_mut(), 0, eb))?;
            *slot = buf;
        }
        Ok(*slot)
    }
}
unsafe fn granule_nans(p: *mut CSiftF2Pull, i: c_int, off: u16, cnt: u16) -> Result<(), sift_host::SiftError> {
    unsafe {
        let idx = i as usize;
        sift_f2_pull_nan_reset(p.cast(), i);
        let has_nan = !opt_slice(pf::<*const *mut u64>(p, OFF_NAN), idx + 1)[idx].is_null();
        let (all_valid, v_valid) = {
            let v = &opt_slice(pf::<*const CSiftVec>(p, OFF_VEC), idx + 1)[idx];
            (v.all_valid, v.valid_mut_ptr())
        };
        if !has_nan || all_valid {
            return Ok(());
        }
        let tags = granule_tags(p, i)?;
        if tags.is_null() {
            return Ok(());
        }
        let valid_sl = opt_slice(v_valid.cast_const(), usize::from(cnt).div_ceil(64));
        let tags_sl = opt_slice(tags, usize::from(off) + usize::from(cnt));
        for j in 0..u32::from(cnt) {
            let ju = j as usize;
            if ((valid_sl[ju >> 6] >> (ju & 63)) & 1) == 0 {
                sift_f2_pull_put_nan(p, i, j, true, tags_sl[usize::from(off) + ju]);
            }
        }
        Ok(())
    }
}
unsafe fn fill_slab_col(p: *mut CSiftF2Pull, i: c_int, off: u16, cnt: u16) -> Result<(), sift_host::SiftError> {
    unsafe {
        let idx = i as usize;
        let col_spec = opt_slice(pspec(p).col, idx + 1)[idx];
        let vec_arr = pf::<*mut CSiftVec>(p, OFF_VEC);
        let (v_type, v_data) = {
            let v = &opt_slice(vec_arr, idx + 1)[idx];
            (v.ty(), v.data_mut_ptr())
        };
        let p_valid = opt_slice(pf::<*const *mut u64>(p, OFF_VALID), idx + 1)[idx];
        let is_bools = !opt_slice(pf::<*const *mut i64>(p, OFF_BOOLS), idx + 1)[idx].is_null();
        let rb = &*pf::<*const CSiftRowBuf>(p, OFF_RB);
        let valid_sl = opt_slice_mut(p_valid, VEC_WORDS);
        valid_sl.fill(0);
        sift_f2_pull_nan_reset(p.cast(), i);
        let mut nulls = false;
        let sv_ptr: *mut MaybeUninit<CSiftStrView> = v_data.cast();
        for j in 0..u32::from(cnt) {
            let cell = rowbuf_cell_direct(rb, col_spec.leaf, u32::from(off) + j);
            let ju = j as usize;
            if col_spec.jtype {
                let mut ok = false;
                let sv = sift_f2_pull_jtype_view(cell.tag, cell.isnull, col_spec.jbase, &mut ok);
                opt_slice_mut(sv_ptr, usize::from(cnt))[ju].write(sv);
                if ok {
                    valid_sl[ju >> 6] |= 1u64 << (ju & 63);
                } else {
                    nulls = true;
                }
                continue;
            }
            if !cell.isnull {
                valid_sl[ju >> 6] |= 1u64 << (ju & 63);
            } else {
                nulls = true;
            }
            pull_put_cell_impl(p, v_type, v_data, j, &cell, is_bools)?;
            sift_f2_pull_put_nan(p, i, j, cell.isnull, cell.tag);
        }
        let v = &mut opt_slice_mut(vec_arr, idx + 1)[idx];
        *v = sift_pg_agg_exec::CSiftVec::from_parts(sift_pg_agg_exec::CSiftVecParts {
            valid: if nulls { p_valid } else { ptr::null_mut() },
            all_valid: !nulls,
            len: cnt,
            dense: true,
            sel: ptr::null_mut(),
            ..v.parts()
        })?;
        Ok(())
    }
}
pub(crate) unsafe fn pull_index_fill_slice_impl(
    p: *mut CSiftF2Pull,
    off: u16,
    cnt: u16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let spec = pspec(p);
        let (ncols, nmasks) = (spec.ncols.max(0) as usize, spec.nmasks.max(0) as usize);
        let (is_slab, vec_arr, cur_arr, cur_on_ptr) = (
            pf::<bool>(p, OFF_IS_SLAB),
            pf::<*mut CSiftVec>(p, OFF_VEC),
            pf::<*mut u8>(p, OFF_CUR),
            pf::<*mut bool>(p, OFF_CUR_ON),
        );
        let (mcur_arr, mcur_on_ptr, rb, gv) = (
            pf::<*mut u8>(p, OFF_MCUR),
            pf::<*mut bool>(p, OFF_MCUR_ON),
            pf::<*const CSiftRowBuf>(p, OFF_RB),
            p.byte_add(OFF_GV).cast(),
        );
        let (gcx, gcx_gen) = (pf::<*mut HostMemCtx>(p, OFF_GCX), pf::<u64>(p, OFF_GCX_GEN));
        let (cols_sl, valid_sl, bools_sl) = (
            opt_slice(spec.col, ncols),
            opt_slice(pf::<*const *mut u64>(p, OFF_VALID), ncols),
            opt_slice(pf::<*const *mut i64>(p, OFF_BOOLS), ncols),
        );
        let cur_on_sl = opt_slice_mut(cur_on_ptr, ncols);
        for i in 0..spec.ncols.max(0) {
            if is_slab {
                fill_slab_col(p, i, off, cnt)?;
                continue;
            }
            let idx = i as usize;
            let (col_spec, bool_buf) = (cols_sl[idx], bools_sl[idx]);
            let cur_ptr = cur_arr.add(idx * SIFT_GRAN_VEC_CURSOR_SIZE).cast();
            let mut has_exc = false;
            {
                let v = &mut opt_slice_mut(vec_arr, ncols)[idx];
                *v = sift_pg_agg_exec::CSiftVec::from_parts(sift_pg_agg_exec::CSiftVecParts {
                    valid: valid_sl[idx],
                    ..v.parts()
                })?;
                if !cur_on_sl[idx] {
                    let ct = if col_spec.jtype {
                        sift_f2_pull_jtype_raw(p.cast(), col_spec.leaf)
                    } else if !bool_buf.is_null() {
                        SVEC_I64
                    } else {
                        v.ty()
                    };
                    call_eb(|eb| {
                        sift_f2as_pg_vec_cursor_open(gv, gcx, col_spec.leaf, ct, cur_ptr, false, eb);
                    })?;
                    cur_on_sl[idx] = true;
                }
                let mut decode_into = |dst: *mut CSiftVec| -> Result<(), sift_host::SiftError> {
                    call_eb(|eb| {
                        sift_f2as_pg_vec_cursor_decode(
                            cur_ptr,
                            u32::from(off),
                            cnt,
                            dst,
                            ptr::null_mut(),
                            &mut has_exc,
                            eb,
                        );
                    })?;
                    core::ptr::write_unaligned(cur_ptr.byte_add(OFF_CUR_DICT_GCX_GEN).cast::<u64>(), gcx_gen);
                    Ok(())
                };
                if col_spec.jtype {
                    let mut b = sift_pg_agg_exec::CSiftVec::from_parts(sift_pg_agg_exec::CSiftVecParts {
                        r#type: sift_f2_pull_jtype_raw(p.cast(), col_spec.leaf),
                        ..v.parts()
                    })?;
                    decode_into(&mut b)?;
                    *v = sift_pg_agg_exec::CSiftVec::from_parts(sift_pg_agg_exec::CSiftVecParts {
                        valid: b.valid_mut_ptr(),
                        all_valid: b.all_valid,
                        ..v.parts()
                    })?;
                    has_exc = false;
                } else if bool_buf.is_null() {
                    decode_into(v)?;
                } else {
                    let mut b = sift_pg_agg_exec::CSiftVec::from_parts(sift_pg_agg_exec::CSiftVecParts {
                        r#type: SVEC_I64,
                        data: bool_buf.cast(),
                        ..v.parts()
                    })?;
                    decode_into(&mut b)?;
                    let cnt_u = usize::from(cnt);
                    let b_valid_sl = if b.all_valid {
                        &[][..]
                    } else {
                        opt_slice(b.valid_mut_ptr().cast_const(), cnt_u.div_ceil(64))
                    };
                    let bool_sl = opt_slice(bool_buf.cast_const(), cnt_u);
                    let sv_ptr: *mut MaybeUninit<CSiftStrView> = v.data_mut_ptr().cast();
                    let sv_sl = opt_slice_mut(sv_ptr, cnt_u);
                    for j in 0..cnt_u {
                        let valid_j = b.all_valid || ((b_valid_sl[j >> 6] >> (j & 63)) & 1) != 0;
                        sv_sl[j].write(if valid_j { bool_text(bool_sl[j]) } else { EMPTY_STRVIEW });
                    }
                    opt_slice_mut(v.data_mut_ptr().add(cnt_u * size_of::<CSiftStrView>()), VEC_PAD).fill(0);
                    *v = sift_pg_agg_exec::CSiftVec::from_parts(sift_pg_agg_exec::CSiftVecParts {
                        r#type: v.ty(),
                        data: v.data_mut_ptr(),
                        ..b.parts()
                    })?;
                }
            }
            if has_exc {
                pull_unholdable_impl(p.cast())?;
            }
            granule_nans(p, i, off, cnt)?;
            pull_patch_col(p, i, off, cnt)?;
            if col_spec.jtype {
                let tags = granule_tags(p, i)?;
                if tags.is_null() {
                    return Ok(());
                }
                sift_f2_pull_fill_jtype(p.cast(), i, tags, off, cnt);
            }
        }
        let masks_spec = opt_slice(spec.mask, nmasks);
        let mbits_sl = opt_slice(pf::<*const *mut u64>(p, OFF_MBITS), nmasks);
        let masks_out = opt_slice_mut(pf::<*mut CSiftVexprMaskIn>(p, OFF_MASKS), nmasks);
        let mcur_on_sl = opt_slice_mut(mcur_on_ptr, nmasks);
        for m in 0..spec.nmasks.max(0) {
            let midx = m as usize;
            let (mb, leaf) = (mbits_sl[midx], masks_spec[midx].leaf);
            if is_slab {
                let mb_sl = opt_slice_mut(mb, VEC_WORDS);
                mb_sl.fill(0);
                for j in 0..u32::from(cnt) {
                    if rowbuf_key_present(rb, leaf, u32::from(off) + j) {
                        let ju = j as usize;
                        mb_sl[ju >> 6] |= 1u64 << (ju & 63);
                    }
                }
            } else {
                let mcur_ptr = mcur_arr.add(midx * SIFT_GRAN_VEC_CURSOR_SIZE).cast();
                if !mcur_on_sl[midx] {
                    call_eb(|eb| {
                        sift_f2as_pg_vec_cursor_open(gv, gcx, leaf, 0, mcur_ptr, true, eb);
                    })?;
                    mcur_on_sl[midx] = true;
                }
                call_eb(|eb| sift_f2as_pg_vec_cursor_key_present(mcur_ptr, off, cnt, mb, eb))?;
                pull_patch_mask(p, m, off, cnt)?;
            }
            masks_out[midx] = CSiftVexprMaskIn { bits: mb, valid: ptr::null() };
        }
        Ok(())
    }
}
pub(crate) unsafe fn pull_index_payload_impl(
    p: *mut CSiftF2Pull,
    i: c_int,
    at: u32,
    len: *mut u32,
) -> Result<*const c_char, sift_host::SiftError> {
    unsafe {
        let idx = i as usize;
        let leaf = opt_slice(pspec(p).col, idx + 1)[idx].leaf;
        if pf::<bool>(p, OFF_IS_SLAB) {
            let rb = pf::<*const CSiftRowBuf>(p, OFF_RB);
            return Ok(rowbuf_payload(rb, leaf, at, len));
        }
        let tags = granule_tags(p, i)?;
        if tags.is_null() {
            return Ok(ptr::null());
        }
        let tag = opt_slice(tags, (at as usize) + 1)[at as usize];
        if !pull_holds_payload(tag, SIFT_COLTAG_STRING, SIFT_COLTAG_ARRAY) {
            return Ok(ptr::null());
        }
        let gv = p.byte_add(OFF_GV).cast();
        let gcx = pf::<*mut HostMemCtx>(p, OFF_GCX);
        call_eb(|eb| sift_f2as_pg_gran_exc_payload(gv, gcx, leaf, at as i32, len, eb))
    }
}
pub(crate) unsafe fn pull_index_tag_impl(p: *mut u8, i: c_int, at: u32) -> Result<u8, sift_host::SiftError> {
    unsafe {
        let p: *mut CSiftF2Pull = p.cast();
        let idx = i as usize;
        let leaf = opt_slice(pspec(p).col, idx + 1)[idx].leaf;
        if pf::<bool>(p, OFF_IS_SLAB) {
            let rb = &*pf::<*const CSiftRowBuf>(p, OFF_RB);
            return Ok(rowbuf_cell_direct(rb, leaf, at).tag);
        }
        if !pf::<*const u8>(p, OFF_GM).is_null() {
            return Ok(sift_abi::col::SIFT_COLTAG_UNSURE);
        }
        let tags = granule_tags(p, i)?;
        if tags.is_null() {
            return Ok(sift_abi::col::SIFT_COLTAG_UNSURE);
        }
        Ok(opt_slice(tags, (at as usize) + 1)[at as usize])
    }
}
