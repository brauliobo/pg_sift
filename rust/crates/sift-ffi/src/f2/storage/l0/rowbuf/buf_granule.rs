//! Granule decoding and C-ABI exports for `rowbuf_ffi`.

use super::buf::*;
use super::*;
use crate::f2d_storage_ffi::abi::CColIn;
use crate::f2d_storage_ffi::granule_abi::{CGranuleView, CStrCell};
use crate::f2d_storage_ffi::granule_core_ffi::{
    sift_exc_reader_close, sift_rs_granule_chunk_len, sift_rs_granule_dict_codes,
    sift_rs_granule_exc_payload_in, sift_rs_granule_f8, sift_rs_granule_ints,
    sift_rs_granule_strs_range, sift_rs_granule_tags, sift_rs_granule_tids_head,
};
use crate::flip7_core_root::range::{
    SiftBound, sift_bound_pack, sift_bound_set_tid, sift_bound_unpack,
};
use crate::r3_f2_gp_ffi::granule_abi::{
    SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR, SIFT_CHINT_AUTO, SIFT_CHINT_LIST,
    sift_r3_mcxt_current, sift_r3_mcxt_switch,
};
use crate::r3_f2_gp_ffi::{err_from_buf, invalid_err};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

fn exc_payload_one(
    v: &CGranuleView,
    col: c_int,
    i: c_int,
) -> Result<(*const c_char, u32), SiftError> {
    // SAFETY: zero-initialized `SiftExcReader` (128 bytes).
    let mut er: crate::f2d_storage_ffi::granule_abi::CExcReader = unsafe { core::mem::zeroed() };
    let mut len = 0u32;
    let mut p: *const c_char = ptr::null();
    let mut eb = SiftErrBuf::zeroed();
    let st =
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_rs_granule_exc_payload_in(v, col, i, &mut er, &mut len, &mut p, &mut eb) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_exc_reader_close(&mut er) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok((p, len))
}

struct DecodedCol {
    nv: Vec<bool>,
    tv: Vec<u8>,
    iv: Vec<i64>,
    fv: Vec<f64>,
    sv: Vec<CStrCell>,
}

fn decode_column(
    rb: &CRowBuf,
    v: &CGranuleView,
    c: usize,
    pc: c_int,
    from: c_int,
    to: c_int,
    code_map: *const CCodeMap,
    remap: *const CColRemap,
) -> Result<DecodedCol, SiftError> {
    let mut len: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    crate::guard::host_try(|eb| {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_rs_granule_chunk_len(v, pc, &mut len, eb) }
    })?;
    let lcap = len.max(1) as usize;
    let mut d = DecodedCol {
        nv: vec![false; lcap],
        tv: vec![0u8; lcap],
        iv: Vec::new(),
        fv: Vec::new(),
        sv: Vec::new(),
    };
    let mut ntags = 0;
    crate::guard::host_try(|eb| {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_rs_granule_tags(v, pc, d.tv.as_mut_ptr(), &mut ntags, eb) }
    })?;
    let num64_scale = if !remap.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ns = unsafe { (*remap).num64_scale };
        if !ns.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *ns.add(c) }
        } else {
            -1
        }
    } else {
        -1
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let kind = unsafe { *rb.kinds.add(c) };
    if num64_scale >= 0 {
        let mut iv = vec![0i64; lcap];
        let st =
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_rs_granule_ints(v, pc, iv.as_mut_ptr(), d.nv.as_mut_ptr(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let m = (to - from).max(1) as usize;
        d.sv = vec![
            CStrCell {
                p: ptr::null(),
                len: 0,
                isnull: true,
                _pad: [0; 3],
            };
            m
        ];
        for r in from..to {
            let ru = r as usize;
            let (mut p, mut sl) = if d.tv[ru] != 0 {
                exc_payload_one(v, pc, r)?
            } else {
                (ptr::null(), 0)
            };
            if p.is_null() && !d.nv[ru] {
                crate::guard::host_try(|eb| {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        sift_r3_rb_num64_datum_try(iv[ru], num64_scale as u8, &mut p, &mut sl, eb)
                    }
                })?;
            }
            d.sv[(r - from) as usize] = CStrCell {
                p,
                len: sl,
                isnull: p.is_null(),
                _pad: [0; 3],
            };
            d.tv[ru] = 0;
        }
    } else if kind == SIFT_CELL_INT as c_int {
        d.iv = vec![0i64; lcap];
        let cm = if !code_map.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let cm_c = unsafe { &*code_map.add(c) };
            if !cm_c.to.is_null() { Some(cm_c) } else { None }
        } else {
            None
        };
        let st = if let Some(cm_c) = cm {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_rs_granule_dict_codes(
                    v,
                    pc,
                    cm_c.to,
                    cm_c.n,
                    d.iv.as_mut_ptr(),
                    d.nv.as_mut_ptr(),
                    &mut eb,
                )
            }
        } else {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_rs_granule_ints(v, pc, d.iv.as_mut_ptr(), d.nv.as_mut_ptr(), &mut eb) }
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
    } else if kind == SIFT_CELL_F8 as c_int {
        d.fv = vec![0.0; lcap];
        let st =
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_rs_granule_f8(v, pc, d.fv.as_mut_ptr(), d.nv.as_mut_ptr(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
    } else {
        let m = (to - from).max(1) as usize;
        d.sv = vec![
            CStrCell {
                p: ptr::null(),
                len: 0,
                isnull: true,
                _pad: [0; 3],
            };
            m
        ];
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { sift_rs_granule_strs_range(v, pc, from, to, false, d.sv.as_mut_ptr(), eb) }
        })?;
    }
    Ok(d)
}

fn store_decoded(
    rb: &mut CRowBuf,
    c: usize,
    dst: usize,
    from: c_int,
    to: c_int,
    v: &CGranuleView,
    pc: c_int,
    d: &DecodedCol,
) -> Result<(), SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let kind = unsafe { *rb.kinds.add(c) };
    for at in from..to {
        let au = at as usize;
        let rel = (at - from) as usize;
        let mut cell = CCell {
            tag: d.tv[au],
            ..CCell::default()
        };
        if kind == SIFT_CELL_STR as c_int {
            cell.isnull = d.sv[rel].isnull;
            cell.s = d.sv[rel].p;
            cell.slen = d.sv[rel].len;
        } else {
            cell.isnull = d.nv[au];
            cell.i = if !d.iv.is_empty() { d.iv[au] } else { 0 };
            cell.f = if !d.fv.is_empty() { d.fv[au] } else { 0.0 };
        }
        if cell.tag != 0 {
            let (xp, xpl) = exc_payload_one(v, pc, at)?;
            cell.xp = xp;
            cell.xplen = xpl;
        }
        set_cell(rb, dst + rel, c, &cell)?;
    }
    Ok(())
}

fn add_granule_rows(
    rb: &mut CRowBuf,
    v: &CGranuleView,
    vers: *const CRowVer,
    spec: &CPartSpec,
    code_map: *const CCodeMap,
    remap: *const CColRemap,
    r0: c_int,
    r1: c_int,
    want: *const bool,
) -> Result<(), SiftError> {
    let null_cell = CCell {
        isnull: true,
        ..CCell::default()
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if !remap.is_null() && unsafe { (*remap).ncols } != rb.ncols {
        return Err(invalid_err(
            "a part is remapped only for a table, whose columns are those of the rows",
        ));
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let old = unsafe { sift_r3_mcxt_current() };
    // SAFETY: creates temporary granule row and column contexts.
    let (tmp, col_cx) = unsafe {
        crate::r3_f2_gp_ffi::p1_codecs_ffi::wire::rb_ctx_create_pair(
            old,
            c"sift granule rows",
            c"sift granule column",
            true,
            sift_r3_rb_ctx_delete,
        )?
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let _ = sift_r3_mcxt_switch(tmp);
    }

    let res: Result<(), SiftError> = (|| {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let n = unsafe { (*v.hdr).nrows as c_int };
        let cnt = r1 - r0;
        let base = rb.n as usize;
        reserve(rb, cnt)?;
        let mut tids = vec![0u64; n.max(1) as usize];
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_rs_granule_tids_head(v, n, tids.as_mut_ptr(), eb) }
        })?;
        for r in r0..r1 {
            let dst_i = base + (r - r0) as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *rb.tid.add(dst_i) = tids[r as usize];
                if !vers.is_null() {
                    let rv = *vers.add(r as usize);
                    *rb.xmin.add(dst_i) = rv.xmin;
                    *rb.cmin.add(dst_i) = rv.cmin;
                } else {
                    *rb.xmin.add(dst_i) = FROZEN_TRANSACTION_ID;
                    *rb.cmin.add(dst_i) = 0;
                }
                *rb.subxid.add(dst_i) = 0;
            }
        }
        drop(tids);

        let nc = rb.ncols as usize;
        let mut first: Vec<Option<Vec<u32>>> = vec![None; nc];
        for (c, first_c) in first.iter_mut().enumerate().take(nc) {
            if rowbuf_is_child(rb, c) {
                continue;
            }
            let pc = if !remap.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *(*remap).phys.add(c) as c_int }
            } else {
                c as c_int
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let constant = pc < 0 || (!want.is_null() && !unsafe { *want.add(c) });
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                let _ = sift_r3_mcxt_switch(col_cx);
            }
            if constant {
                let fill_c = if pc < 0 {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { &*(*remap).missing.add(c) }
                } else {
                    &null_cell
                };
                for i in 0..cnt as usize {
                    set_cell(rb, base + i, c, fill_c)?;
                }
            } else {
                let d = decode_column(rb, v, c, pc, r0, r1, code_map, remap)?;
                store_decoded(rb, c, base, r0, r1, v, pc, &d)?;
                if rowbuf_is_group(rb, c) {
                    let mut es = vec![0u32; n as usize + 1];
                    for r in 0..n as usize {
                        es[r + 1] = es[r] + if d.nv[r] { 0 } else { d.iv[r] as u32 };
                    }
                    *first_c = Some(es);
                }
            }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_rb_ctx_reset(col_cx) };
        }

        for gi in 0..rb.ngroups as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let g = unsafe { *rb.groups.add(gi) } as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let cur_nelem = unsafe { *rb.nelem.add(g) };
            let Some(ref fg) = first[g] else {
                for r in r0..=r1 {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *(*rb.estart.add(g)).add(base + (r - r0) as usize) = cur_nelem };
                }
                continue;
            };
            let from = fg[r0 as usize];
            let total = fg[r1 as usize] - from;
            for r in r0..=r1 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    *(*rb.estart.add(g)).add(base + (r - r0) as usize) =
                        cur_nelem + fg[r as usize] - from;
                }
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let k0 = unsafe { *rb.child_off.add(gi) } as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let k1 = unsafe { *rb.child_off.add(gi + 1) } as usize;
            for k in k0..k1 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let c = unsafe { *rb.children.add(k) } as usize;
                let pc = if !remap.is_null() {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *(*remap).phys.add(c) as c_int }
                } else {
                    c as c_int
                };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                if !want.is_null() && !unsafe { *want.add(c) } {
                    continue;
                }
                reserve_elems(rb, c, cur_nelem as u64 + total as u64)?;
                if pc < 0 {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let miss = unsafe { &*(*remap).missing.add(c) };
                    for i in 0..total as usize {
                        set_cell(rb, cur_nelem as usize + i, c, miss)?;
                    }
                    continue;
                }
                if total == 0 {
                    continue;
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    let _ = sift_r3_mcxt_switch(col_cx);
                }
                let d = decode_column(
                    rb,
                    v,
                    c,
                    pc,
                    from as c_int,
                    (from + total) as c_int,
                    code_map,
                    remap,
                )?;
                store_decoded(
                    rb,
                    c,
                    cur_nelem as usize,
                    from as c_int,
                    (from + total) as c_int,
                    v,
                    pc,
                    &d,
                )?;
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_rb_ctx_reset(col_cx) };
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *rb.nelem.add(g) += total };
        }

        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            let _ = sift_r3_mcxt_switch(tmp);
        }
        let mut cells = vec![CCell::default(); nc];
        for i in 0..cnt as usize {
            for k in 0..spec.nsort as usize {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let sc = unsafe { *spec.sort_cols.add(k) } as usize;
                cells[sc] = rowbuf_cell_impl(rb, sc, base + i);
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let tid = unsafe { *rb.tid.add(base + i) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let key_dst = unsafe { (*rb.keys.add(base + i)).as_mut_ptr() };
            pack_row_key(spec, cells.as_ptr(), Some(tid), key_dst)?;
        }
        rb.n += cnt;
        Ok(())
    })();

    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let _ = sift_r3_mcxt_switch(old);
        sift_r3_rb_ctx_delete(tmp);
    }
    res
}

// ---- Non-throwing direct C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_cell(rb: *const CRowBuf, c: c_int, idx: c_int) -> CCell {
    // SAFETY: caller passes valid rowbuf, col, and row/elem idx.
    rowbuf_cell_impl(unsafe { &*rb }, c as usize, idx as usize)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_set_tid(rb: *mut CRowBuf, r: c_int, tid: u64) {
    // SAFETY: caller passes valid rowbuf and row index.
    let rb = unsafe { &mut *rb };
    let ru = r as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *rb.tid.add(ru) = tid;
        let mut b: SiftBound = core::mem::zeroed();
        let kp = (*rb.keys.add(ru)).as_mut_ptr();
        if sift_bound_unpack(kp.cast_const(), &mut b) && sift_bound_set_tid(&mut b, tid) {
            sift_bound_pack(&b, kp);
        }
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_rows(
    rb: *mut CRowBuf,
    cols: *mut CColIn,
    spec: *const CPartSpec,
) -> CRows {
    // SAFETY: caller passes valid rowbuf, `cols[ncols]`, and spec.
    let rb = unsafe { &*rb };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let spec = unsafe { &*spec };
    for c in 0..rb.ncols as usize {
        let raw_h = if !spec.hints.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *spec.hints.add(c) }
        } else {
            SIFT_CHINT_AUTO
        };
        let hint = if rowbuf_is_group(rb, c) {
            SIFT_CHINT_LIST
        } else {
            raw_h & !SIFT_CHINT_ASTEXT
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let key_leaf = !spec.key_leaf.is_null() && unsafe { *spec.key_leaf.add(c) };
        let scale = if !spec.scales.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *spec.scales.add(c) as i8 }
        } else {
            0
        };
        let group1 = if rowbuf_is_child(rb, c) {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            (unsafe { *rb.parent.add(c) } + 1) as u16
        } else {
            0
        };
        let eoff = if rowbuf_is_group(rb, c) {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { (*rb.estart.add(c)).cast_const() }
        } else {
            ptr::null()
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *cols.add(c) = CColIn {
                kind: *rb.kinds.add(c),
                _pad0: 0,
                i: (*rb.i.add(c)).cast_const(),
                f: (*rb.f.add(c)).cast_const(),
                s: (*rb.s.add(c)).cast_const(),
                slen: (*rb.slen.add(c)).cast_const(),
                isnull: (*rb.isnull.add(c)).cast_const(),
                tag: (*rb.tag.add(c)).cast_const(),
                hint,
                _pad1: u8::from(key_leaf),
                scale,
                _pad2: 0,
                group1,
                _pad3: 0,
                eoff,
                _res0: (*rb.xpay.add(c)).cast(),
                _res1: (*rb.xplen.add(c)).cast(),
                dcode: ptr::null(),
                pdict: ptr::null(),
                astext: !spec.hints.is_null() && (raw_h & SIFT_CHINT_ASTEXT) != 0,
                _tail: [0; 15],
            };
        }
    }
    // SAFETY: zero-initialized `CRows` with populated fields.
    let mut rows: CRows = unsafe { core::mem::zeroed() };
    rows.nrows = rb.n;
    rows.ncols = rb.ncols;
    rows.tid = rb.tid.cast_const();
    rows.xmin = rb.xmin.cast_const();
    rows.cmin = rb.cmin.cast_const();
    rows.cols = cols.cast_const();
    rows.keys = rb.keys.cast_const();
    rows.sort_cols = spec.sort_cols;
    rows.sort_flags = spec.sort_flags.as_ptr();
    rows.nsort = spec.nsort;
    rows.preagg = spec.preagg;
    rows.preagg_decl = spec.preagg_decl;
    rows.map_key = spec.map_key;
    rows.time_col = spec.time_col;
    rows.time_cols = spec.time_cols;
    rows.compress_alg = spec.compress_alg;
    rows.kll = spec.kll;
    rows.skip_decl = spec.skip_decl;
    rows.col_ids = spec.col_ids;
    rows.ncol_ids = spec.ncol_ids;
    rows.defaults = spec.defaults;
    rows.defaults_len = spec.defaults_len;
    rows.defaults_stamp = spec.defaults_stamp;
    rows
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_free(rb: *mut CRowBuf) {
    if !rb.is_null() {
        // SAFETY: deletes the rowbuf's memory context.
        unsafe { sift_r3_rb_ctx_delete((*rb).cx) };
    }
}

// ---- Throwing entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_rowbuf_new_named(
    spec: *const CPartSpec,
    name: *const c_char,
    out: *mut *mut CRowBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rb = rowbuf_new_named_impl(unsafe { &*spec }, name)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = rb };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_rowbuf_reserve_child(
    rb: *mut CRowBuf,
    c: c_int,
    extra: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rb = unsafe { &mut *rb };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let parent = unsafe { *rb.parent.add(c as usize) } as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let cur = unsafe { *rb.nelem.add(parent) };
        reserve_elems(rb, c as usize, cur as u64 + extra as u64)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_rowbuf_add(
    rb: *mut CRowBuf,
    tid: u64,
    xmin: u32,
    cmin: u32,
    subxid: u32,
    key: *const u8,
    cells: *const CCell,
    elem: *const *const CCell,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rb = unsafe { &mut *rb };
        row_begin(rb, tid, xmin, cmin, subxid, key)?;
        for c in 0..rb.ncols as usize {
            if !rowbuf_is_child(rb, c) {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                set_cell(rb, rb.n as usize, c, unsafe { &*cells.add(c) })?;
            }
        }
        for gi in 0..rb.ngroups as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let g = unsafe { *rb.groups.add(gi) } as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let gc = unsafe { &*cells.add(g) };
            let cnt = if gc.isnull { 0 } else { gc.i as u32 };
            group_begin(rb, gi, cnt)?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let k0 = unsafe { *rb.child_off.add(gi) } as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let k1 = unsafe { *rb.child_off.add(gi + 1) } as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let base_e = unsafe { *rb.nelem.add(g) } as usize;
            for k in k0..k1 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let ch = unsafe { *rb.children.add(k) } as usize;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let ec = unsafe { *elem.add(ch) };
                for j in 0..cnt as usize {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    set_cell(rb, base_e + j, ch, unsafe { &*ec.add(j) })?;
                }
            }
            group_end(rb, gi, cnt);
        }
        rb.n += 1;
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_rowbuf_copy_row(
    dst: *mut CRowBuf,
    src: *const CRowBuf,
    r: c_int,
    xmin: u32,
    cmin: u32,
    subxid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let dst = unsafe { &mut *dst };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let src = unsafe { &*src };
        let ru = r as usize;
        row_begin(
            dst,
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *src.tid.add(ru) },
            xmin,
            cmin,
            subxid,
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { (*src.keys.add(ru)).as_ptr() },
        )?;
        for c in 0..dst.ncols as usize {
            if !rowbuf_is_child(dst, c) {
                let cell = rowbuf_cell_impl(src, c, ru);
                set_cell(dst, dst.n as usize, c, &cell)?;
            }
        }
        for gi in 0..dst.ngroups as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let g = unsafe { *dst.groups.add(gi) } as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let first = unsafe { *(*src.estart.add(g)).add(ru) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let cnt = unsafe { *(*src.estart.add(g)).add(ru + 1) } - first;
            group_begin(dst, gi, cnt)?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let k0 = unsafe { *dst.child_off.add(gi) } as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let k1 = unsafe { *dst.child_off.add(gi + 1) } as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let base_e = unsafe { *dst.nelem.add(g) } as usize;
            for k in k0..k1 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let ch = unsafe { *dst.children.add(k) } as usize;
                for j in 0..cnt as usize {
                    let cell = rowbuf_cell_impl(src, ch, first as usize + j);
                    set_cell(dst, base_e + j, ch, &cell)?;
                }
            }
            group_end(dst, gi, cnt);
        }
        dst.n += 1;
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_row_key(
    spec: *const CPartSpec,
    cells: *const CCell,
    tid: u64,
    has_tid: bool,
    key: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        pack_row_key(
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &*spec },
            cells,
            if has_tid { Some(tid) } else { None },
            key,
        )
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_rowbuf_add_granule_ex(
    rb: *mut CRowBuf,
    v: *const CGranuleView,
    vers: *const CRowVer,
    spec: *const CPartSpec,
    code_map: *const CCodeMap,
    remap: *const CColRemap,
    r0: c_int,
    r1: c_int,
    want: *const bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        add_granule_rows(
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &mut *rb },
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &*v },
            vers,
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &*spec },
            code_map,
            remap,
            r0,
            r1,
            want,
        )
    })
}
