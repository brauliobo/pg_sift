//! Host bridge and C-caller trampolines for JSONB/array shredding
//! (replaces `src/host_pg/col_shred_pg.c` and `sift_flip7_jsonb_*` / `sift_col_shred_*`).

use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::flip3_f2_storage::shred_spec_ffi::{CSiftShredSpec, sift_rs_shred_spec_parse};
use crate::flip7_core_root::col_jsonb::{
    SiftColShredAdapter, SlotData, SpecColInfo, SpecGroupInfo, sift_rs_col_shred_add_present,
    sift_rs_col_shred_create_for, sift_rs_col_shred_index_paths, sift_rs_col_shred_row_rc,
};
use crate::r3_col_ffi::am_host_a::{
    cm_pstrdup, cm_q, cm_rel_info, sift_cpg_mcxt_current, sift_cpg_mcxt_switch, sift_cpg_palloc,
    sift_r3_raise_err_try,
};
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_col_ffi::shred_abi::{CSiftShred, CSiftShredLimits, PayFn};
use crate::r3_col_ffi::shred_exports::{
    sift_rs_shred_begin, sift_rs_shred_create, sift_rs_shred_enter, sift_rs_shred_finish,
    sift_rs_shred_key, sift_shred_in_row, sift_shred_leave, sift_shred_pay,
};
use crate::r3_col_ffi::shred_pg::{
    CR3ArrElem, CR3JsonbVal, sift_rs_shred_array, sift_rs_shred_jsonb, sift_rs_shred_value_rc,
};
use crate::r3_col_ffi::shred_recheck::{CSiftShredRecheck, sift_shred_recheck_begin};
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

use sift_abi::pg::JSONBOID;

pub(crate) use super::shred_host_b::{
    col_shred_create_for_try, col_shred_create_try, sift_col_shred_create,
    sift_col_shred_create_for, sift_col_shred_row, sift_col_shred_row_rc,
    sift_flip7_jsonb_desc_attr_info, sift_flip7_jsonb_doc_group_info,
    sift_flip7_jsonb_doc_group_key, sift_flip7_jsonb_doc_pay, sift_flip7_jsonb_doc_slot,
    sift_flip7_jsonb_index_desc, sift_flip7_jsonb_present_mask, sift_flip7_jsonb_shred_ensure,
    sift_flip7_jsonb_shred_row_fill, sift_flip7_jsonb_shred_set_pay_fn, sift_flip7_jsonb_spec_col,
    sift_flip7_jsonb_spec_group, sift_flip7_jsonb_spec_parse, sift_r3_arr_iter_begin,
    sift_r3_arr_iter_end, sift_r3_arr_iter_next, sift_r3_int8_out, sift_r3_recheck_format_type,
    sift_r3_recheck_init_fmgr, sift_r3_recheck_input_call_safe,
    sift_r3_recheck_json_null_cast_raises, sift_r3_recheck_numeric_int8,
    sift_r3_recheck_save_error, sift_r3_recheck_value_text, sift_shred_array, sift_shred_begin,
    sift_shred_create, sift_shred_enter, sift_shred_finish, sift_shred_held_int, sift_shred_jsonb,
    sift_shred_key, sift_shred_value_rc,
};

pub(super) use super::am_host_b::SIFT_COL_PRESENT_NULLABLE;
pub(super) use super::shred_abi::{
    SIFT_SHRED_MAP, SIFT_SHRED_NO_KEY, SIFT_SHRED_SKIP, SIFT_SHRED_STOP,
};
pub(super) use super::shred_pg::{JBV_BINARY, JBV_BOOL, JBV_NULL, JBV_NUMERIC, JBV_STRING};
pub(super) use super::suggest_walk::{
    WJB_BEGIN_ARRAY, WJB_BEGIN_OBJECT, WJB_DONE, WJB_ELEM, WJB_END_ARRAY, WJB_END_OBJECT, WJB_KEY,
    WJB_VALUE,
};

pub(super) const SIFT_SHRED_RECHECK_ELEMS: u32 = 16_777_216;
pub(super) const SIFT_SHRED_RECHECK_BYTES: u32 = 268_435_456;
pub(super) const SIFT_COL_PRESENT_NONE: c_int = 1;

unsafe extern "C" {
    pub(super) fn sift_cm_shred_q(op: i32, c: *mut CpgCall);
    pub(super) fn sift_cm_shred_op(op: i32, c: *mut CpgCall, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_shred_pay_jsonb(ev: *const c_void, len: *mut u32) -> *const c_char;
}

pub(super) const JENTRY_OFFLENMASK: u32 = 0x0FFF_FFFF;
pub(super) const JENTRY_TYPEMASK: u32 = 0x7000_0000;
pub(super) const JENTRY_HAS_OFF: u32 = 0x8000_0000;
pub(super) const JENTRY_ISSTRING: u32 = 0x0000_0000;
pub(super) const JENTRY_ISNUMERIC: u32 = 0x1000_0000;
pub(super) const JENTRY_ISBOOL_FALSE: u32 = 0x2000_0000;
pub(super) const JENTRY_ISBOOL_TRUE: u32 = 0x3000_0000;
pub(super) const JENTRY_ISNULL: u32 = 0x4000_0000;
pub(super) const JENTRY_ISCONTAINER: u32 = 0x5000_0000;
pub(super) const JB_CMASK: u32 = 0x0FFF_FFFF;
pub(super) const JB_FSCALAR: u32 = 0x1000_0000;
pub(super) const JB_FOBJECT: u32 = 0x2000_0000;
pub(super) const JB_FARRAY: u32 = 0x4000_0000;

pub(super) const JBV_ARRAY: c_int = 0x10;
pub(super) const JBV_OBJECT: c_int = 0x11;

pub(super) const JBI_ARRAY_START: u8 = 0;
pub(super) const JBI_ARRAY_ELEM: u8 = 1;
pub(super) const JBI_OBJECT_START: u8 = 2;
pub(super) const JBI_OBJECT_KEY: u8 = 3;
pub(super) const JBI_OBJECT_VALUE: u8 = 4;

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct FastJbIter {
    pub(super) children: *const u32,
    pub(super) data: *const u8,
    pub(super) n: u32,
    pub(super) idx: u32,
    pub(super) key_off: u32,
    pub(super) val_off: u32,
    pub(super) state: u8,
    pub(super) is_scalar: bool,
}

impl Default for FastJbIter {
    fn default() -> Self {
        Self {
            children: ptr::null(),
            data: ptr::null(),
            n: 0,
            idx: 0,
            key_off: 0,
            val_off: 0,
            state: 0,
            is_scalar: false,
        }
    }
}

std::thread_local! {
    static FAST_JB_POOL: core::cell::UnsafeCell<[FastJbIter; 32]> =
        core::cell::UnsafeCell::new([FastJbIter::default(); 32]);
    static FAST_JB_BUSY: Cell<u32> = const { Cell::new(0) };
}

#[inline]
pub(super) unsafe fn sh_q(op: i32, c: &mut CpgCall) {
    unsafe { sift_cm_shred_q(op, c) };
}

#[inline]
pub(super) unsafe fn sh_op(op: i32, c: &mut CpgCall, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_cm_shred_op(op, c, err) }
}

// ---- shred_abi.rs / shred_pg.rs / shred_recheck.rs host wrappers ----

pub(crate) unsafe fn sift_r3_shred_ctx_create(
    parent: *mut HostMemCtx,
    _name: *const c_char,
    cached: bool,
    small: bool,
    out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = ptr::null_mut() };
    let mut c = CpgCall::default()
        .p(0, parent.cast())
        .b(0, cached)
        .b(1, small);
    let st = unsafe { sh_op(1, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[1].cast() };
    }
    st
}

pub(crate) unsafe fn sift_r3_shred_ctx_delete(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        let mut eb = SiftErrBuf::default();
        let _ = unsafe { crate::r3_col_ffi::pg_prim::sift_host_pg_mcxt_delete(cx, &mut eb) };
    }
}

pub(crate) unsafe fn sift_r3_memctx_reset(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        let mut eb = SiftErrBuf::default();
        let _ = unsafe { crate::r3_col_ffi::pg_prim::sift_host_pg_mcxt_reset(cx, &mut eb) };
    }
}

pub(crate) unsafe fn sift_r3_shred_limit(which: c_int, def: u32) -> u32 {
    let mut c = CpgCall::default().i(0, which as i64).u(0, def as u64);
    unsafe { sh_q(2, &mut c) };
    c.u[1] as u32
}

pub(crate) unsafe fn sift_r3_shred_call_pay_fn(
    pay_fn: PayFn,
    ev: *const c_void,
    len_out: *mut u32,
    bytes_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *len_out = 0;
        *bytes_out = ptr::null();
    }
    let mut c = CpgCall::default()
        .p(0, pay_fn as *mut c_void)
        .p(1, ev as *mut c_void);
    let st = unsafe { sh_op(2, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *bytes_out = c.p[2].cast();
            *len_out = c.u[0] as u32;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_check_stack_depth(err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    unsafe { sh_op(3, &mut c, err) }
}

#[inline]
pub(super) unsafe fn write_jbv(jbv_buf: *mut c_void, ty: c_int, a: usize, b: usize, c: u8) {
    // Matches PG struct JsonbValue on 64-bit little-endian:
    // offset 0: enum jbvType type (u32)
    // offset 8: union { numeric(*mut), boolean(u8), string{len:i32, val:*mut}, array{nElems:i32, elems:*mut, rawScalar:u8}, object{nPairs:i32, pairs:*mut}, binary{len:i32, data:*mut} }
    let base = jbv_buf.cast::<u8>();
    unsafe {
        ptr::write(base.cast::<u32>(), ty as u32);
        match ty {
            JBV_NULL => {}
            JBV_BOOL => ptr::write(base.add(8), c),
            JBV_NUMERIC => ptr::write(base.add(8).cast::<usize>(), a),
            JBV_STRING | JBV_BINARY => {
                ptr::write(base.add(8).cast::<i32>(), b as i32);
                ptr::write(base.add(16).cast::<usize>(), a);
            }
            JBV_OBJECT => {
                ptr::write(base.add(8).cast::<i32>(), b as i32);
                ptr::write(base.add(16).cast::<usize>(), 0);
            }
            JBV_ARRAY => {
                ptr::write(base.add(8).cast::<i32>(), b as i32);
                ptr::write(base.add(16).cast::<usize>(), 0);
                ptr::write(base.add(24), c);
            }
            _ => {}
        }
    }
}

#[inline]
pub(super) unsafe fn fast_jb_off(children: *const u32, idx: u32) -> u32 {
    let mut off = 0u32;
    let mut i = idx as i32 - 1;
    while i >= 0 {
        let je = unsafe { *children.add(i as usize) };
        off = off.wrapping_add(je & JENTRY_OFFLENMASK);
        if (je & JENTRY_HAS_OFF) != 0 {
            break;
        }
        i -= 1;
    }
    off
}

#[inline]
pub(super) unsafe fn fast_jb_fill(
    je: u32,
    data: *const u8,
    off: u32,
    jbv_buf: *mut c_void,
    out: *mut CR3JsonbVal,
) -> bool {
    let len = if (je & JENTRY_HAS_OFF) != 0 {
        (je & JENTRY_OFFLENMASK).wrapping_sub(off)
    } else {
        je & JENTRY_OFFLENMASK
    };
    match je & JENTRY_TYPEMASK {
        JENTRY_ISSTRING => {
            let p = unsafe { data.add(off as usize) };
            unsafe {
                write_jbv(jbv_buf, JBV_STRING, p as usize, len as usize, 0);
                *out = CR3JsonbVal {
                    ty: JBV_STRING as c_int,
                    boolean: false,
                    ptr: p.cast(),
                    len: len as c_int,
                };
            }
            true
        }
        JENTRY_ISNUMERIC => {
            let al = (off + 3) & !3;
            let p = unsafe { data.add(al as usize) };
            unsafe {
                write_jbv(jbv_buf, JBV_NUMERIC, p as usize, 0, 0);
                *out = CR3JsonbVal {
                    ty: JBV_NUMERIC as c_int,
                    boolean: false,
                    ptr: p.cast(),
                    len: 0,
                };
            }
            true
        }
        JENTRY_ISBOOL_TRUE | JENTRY_ISBOOL_FALSE => {
            let b = (je & JENTRY_TYPEMASK) == JENTRY_ISBOOL_TRUE;
            unsafe {
                write_jbv(jbv_buf, JBV_BOOL, 0, 0, b as u8);
                *out = CR3JsonbVal {
                    ty: JBV_BOOL as c_int,
                    boolean: b,
                    ptr: ptr::null(),
                    len: 0,
                };
            }
            true
        }
        JENTRY_ISNULL => {
            unsafe {
                write_jbv(jbv_buf, JBV_NULL, 0, 0, 0);
                *out = CR3JsonbVal {
                    ty: JBV_NULL as c_int,
                    boolean: false,
                    ptr: ptr::null(),
                    len: 0,
                };
            }
            true
        }
        JENTRY_ISCONTAINER => {
            let al = (off + 3) & !3;
            let bl = (len - (al - off)) as c_int;
            let p = unsafe { data.add(al as usize) };
            unsafe {
                write_jbv(jbv_buf, JBV_BINARY, p as usize, bl as usize, 0);
                *out = CR3JsonbVal {
                    ty: JBV_BINARY as c_int,
                    boolean: false,
                    ptr: p.cast(),
                    len: bl,
                };
            }
            true
        }
        _ => false,
    }
}

pub(crate) unsafe fn sift_r3_jb_root_info(
    jb: *const c_void,
    is_scalar: *mut bool,
    cont_out: *mut *const c_void,
    cont_len_out: *mut c_int,
) {
    let vl_hdr = unsafe { *jb.cast::<u32>() };
    let varsize = (vl_hdr >> 2) as c_int;
    let cont = unsafe { jb.cast::<u8>().add(4) };
    let jc_hdr = unsafe { *cont.cast::<u32>() };
    unsafe {
        *is_scalar = (jc_hdr & JB_FSCALAR) != 0;
        *cont_out = cont.cast();
        *cont_len_out = varsize - 4;
    }
}

pub(crate) unsafe fn sift_r3_jb_container_size(cont: *const c_void) -> u32 {
    unsafe { *cont.cast::<u32>() & JB_CMASK }
}

pub(crate) unsafe fn sift_r3_jb_container_is_array(cont: *const c_void) -> bool {
    unsafe { (*cont.cast::<u32>() & JB_FARRAY) != 0 }
}

pub(crate) unsafe fn sift_r3_jb_init_binary_val(
    jbv_buf: *mut c_void,
    cont: *const c_void,
    len: c_int,
) {
    unsafe { write_jbv(jbv_buf, JBV_BINARY, cont as usize, len as usize, 0) };
}

pub(crate) unsafe fn sift_r3_jb_get_key(
    cont: *const c_void,
    key: *const c_char,
    len: c_int,
    jbv_buf: *mut c_void,
    out: *mut CR3JsonbVal,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *found_out = false };
    let hdr = unsafe { *cont.cast::<u32>() };
    if (hdr & JB_FOBJECT) != 0 {
        let n = hdr & JB_CMASK;
        if n == 0 {
            return SiftStatus::Ok;
        }
        let ch = unsafe { cont.cast::<u32>().add(1) };
        let data = unsafe { ch.add((2 * n) as usize).cast::<u8>() };
        let (mut lo, mut hi) = (0u32, n);
        let kslice = unsafe { core::slice::from_raw_parts(key.cast::<u8>(), len as usize) };
        while lo < hi {
            let mid = lo + ((hi - lo) >> 1);
            let je = unsafe { *ch.add(mid as usize) };
            let off = unsafe { fast_jb_off(ch, mid) };
            let kl = if (je & JENTRY_HAS_OFF) != 0 {
                (je & JENTRY_OFFLENMASK).wrapping_sub(off)
            } else {
                je & JENTRY_OFFLENMASK
            };
            let cmp = if kl != len as u32 {
                kl.cmp(&(len as u32))
            } else {
                unsafe { core::slice::from_raw_parts(data.add(off as usize), len as usize) }
                    .cmp(kslice)
            };
            match cmp {
                core::cmp::Ordering::Equal => {
                    let voff = unsafe { fast_jb_off(ch, n + mid) };
                    if unsafe {
                        fast_jb_fill(*ch.add((n + mid) as usize), data, voff, jbv_buf, out)
                    } {
                        unsafe { *found_out = true };
                        return SiftStatus::Ok;
                    }
                    break;
                }
                core::cmp::Ordering::Less => lo = mid + 1,
                core::cmp::Ordering::Greater => hi = mid,
            }
        }
        if lo >= hi {
            return SiftStatus::Ok;
        }
    }
    let mut c = CpgCall::default()
        .p(0, cont as *mut c_void)
        .p(1, key as *mut c_void)
        .i(0, len as i64)
        .p(2, jbv_buf)
        .p(3, out.cast());
    let st = unsafe { sh_op(4, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *found_out = c.b[0] };
    }
    st
}

pub(crate) unsafe fn sift_r3_jb_iter_init(
    cont: *const c_void,
    it_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *it_out = ptr::null_mut() };
    let hdr = unsafe { *cont.cast::<u32>() };
    let is_obj = (hdr & JB_FOBJECT) != 0;
    let is_arr = (hdr & JB_FARRAY) != 0;
    if is_obj || is_arr {
        let pooled = FAST_JB_BUSY.with(|busy| {
            let fm = !busy.get();
            if fm == 0 {
                return ptr::null_mut();
            }
            let slot = fm.trailing_zeros() as usize;
            busy.set(busy.get() | (1u32 << slot));
            FAST_JB_POOL.with(|pool| {
                let fi = unsafe { &mut (*pool.get())[slot] };
                let n = hdr & JB_CMASK;
                let ch = unsafe { cont.cast::<u32>().add(1) };
                *fi = FastJbIter {
                    children: ch,
                    data: unsafe {
                        ch.add((if is_obj { 2 * n } else { n }) as usize)
                            .cast::<u8>()
                    },
                    n,
                    idx: 0,
                    key_off: 0,
                    val_off: if is_obj {
                        unsafe { fast_jb_off(ch, n) }
                    } else {
                        0
                    },
                    state: if is_obj {
                        JBI_OBJECT_START
                    } else {
                        JBI_ARRAY_START
                    },
                    is_scalar: !is_obj && (hdr & JB_FSCALAR) != 0,
                };
                (fi as *mut FastJbIter).cast::<c_void>()
            })
        });
        if !pooled.is_null() {
            unsafe { *it_out = pooled };
            return SiftStatus::Ok;
        }
    }
    let mut c = CpgCall::default();
    c.p[0] = cont as *mut c_void;
    let st = unsafe { sh_op(5, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *it_out = c.p[1] };
    }
    st
}

#[inline]
pub(super) fn fast_jb_slot(raw: *mut c_void) -> Option<usize> {
    FAST_JB_POOL.with(|pool| {
        let base = pool.get() as usize;
        let off = (raw as usize).wrapping_sub(base);
        let sz = core::mem::size_of::<[FastJbIter; 32]>();
        if off < sz {
            Some(off / core::mem::size_of::<FastJbIter>())
        } else {
            None
        }
    })
}

pub(crate) unsafe fn sift_r3_jb_iter_next(
    it_io: *mut *mut c_void,
    jbv_buf: *mut c_void,
    out: *mut CR3JsonbVal,
    tok_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let raw = unsafe { *it_io };
    if !raw.is_null() {
        if let Some(slot) = fast_jb_slot(raw) {
            let fi = unsafe { &mut *raw.cast::<FastJbIter>() };
            let release = |tok: c_int, st: SiftStatus| {
                FAST_JB_BUSY.with(|b| b.set(b.get() & !(1u32 << slot)));
                unsafe {
                    *it_io = ptr::null_mut();
                    *tok_out = tok;
                }
                st
            };
            match fi.state {
                JBI_OBJECT_START => {
                    unsafe { write_jbv(jbv_buf, JBV_OBJECT, 0, fi.n as usize, 0) };
                    fi.state = JBI_OBJECT_KEY;
                    unsafe { *tok_out = WJB_BEGIN_OBJECT };
                    return SiftStatus::Ok;
                }
                JBI_OBJECT_KEY => {
                    if fi.idx >= fi.n {
                        return release(WJB_END_OBJECT, SiftStatus::Ok);
                    }
                    let je = unsafe { *fi.children.add(fi.idx as usize) };
                    let off = fi.key_off;
                    let len = if (je & JENTRY_HAS_OFF) != 0 {
                        (je & JENTRY_OFFLENMASK).wrapping_sub(off)
                    } else {
                        je & JENTRY_OFFLENMASK
                    };
                    let p = unsafe { fi.data.add(off as usize) };
                    unsafe {
                        write_jbv(jbv_buf, JBV_STRING, p as usize, len as usize, 0);
                        *out = CR3JsonbVal {
                            ty: JBV_STRING as c_int,
                            boolean: false,
                            ptr: p.cast(),
                            len: len as c_int,
                        };
                    }
                    fi.key_off = off.wrapping_add(len);
                    fi.state = JBI_OBJECT_VALUE;
                    unsafe { *tok_out = WJB_KEY };
                    return SiftStatus::Ok;
                }
                JBI_OBJECT_VALUE => {
                    let je = unsafe { *fi.children.add((fi.n + fi.idx) as usize) };
                    if unsafe { fast_jb_fill(je, fi.data, fi.val_off, jbv_buf, out) } {
                        fi.val_off = if (je & JENTRY_HAS_OFF) != 0 {
                            je & JENTRY_OFFLENMASK
                        } else {
                            fi.val_off.wrapping_add(je & JENTRY_OFFLENMASK)
                        };
                        fi.idx += 1;
                        fi.state = JBI_OBJECT_KEY;
                        unsafe { *tok_out = WJB_VALUE };
                        return SiftStatus::Ok;
                    }
                    return release(WJB_DONE, SiftStatus::ErrCorruptData);
                }
                JBI_ARRAY_START => {
                    unsafe { write_jbv(jbv_buf, JBV_ARRAY, 0, fi.n as usize, fi.is_scalar as u8) };
                    fi.state = JBI_ARRAY_ELEM;
                    unsafe { *tok_out = WJB_BEGIN_ARRAY };
                    return SiftStatus::Ok;
                }
                JBI_ARRAY_ELEM => {
                    if fi.idx >= fi.n {
                        return release(WJB_END_ARRAY, SiftStatus::Ok);
                    }
                    let je = unsafe { *fi.children.add(fi.idx as usize) };
                    if unsafe { fast_jb_fill(je, fi.data, fi.key_off, jbv_buf, out) } {
                        fi.key_off = if (je & JENTRY_HAS_OFF) != 0 {
                            je & JENTRY_OFFLENMASK
                        } else {
                            fi.key_off.wrapping_add(je & JENTRY_OFFLENMASK)
                        };
                        fi.idx += 1;
                        unsafe { *tok_out = WJB_ELEM };
                        return SiftStatus::Ok;
                    }
                    return release(WJB_DONE, SiftStatus::ErrCorruptData);
                }
                _ => return release(WJB_DONE, SiftStatus::ErrCorruptData),
            }
        }
    }
    let mut c = CpgCall::default()
        .p(0, it_io.cast())
        .p(1, jbv_buf)
        .p(2, out.cast());
    let st = unsafe { sh_op(6, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *tok_out = c.i[0] as c_int };
    }
    st
}

pub(crate) unsafe fn sift_r3_jb_iter_free(it: *mut c_void) {
    if it.is_null() {
        return;
    }
    if let Some(slot) = fast_jb_slot(it) {
        FAST_JB_BUSY.with(|b| b.set(b.get() & !(1u32 << slot)));
    } else if !it.is_null() {
        unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_pfree(it) };
    }
}

pub(crate) unsafe fn sift_r3_numeric_scale(
    num: *const c_void,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let b0 = unsafe { *num.cast::<u8>() };
    // Uncompressed, non-external PG varlena (little-endian): 1-byte header has bit 0 set and != 0x01; 4-byte uncompressed has bits 0..1 == 0
    let data = if (b0 & 1) != 0 && b0 != 1 {
        Some(unsafe { num.cast::<u8>().add(1) })
    } else if (b0 & 3) == 0 {
        Some(unsafe { num.cast::<u8>().add(4) })
    } else {
        None
    };
    if let Some(p) = data {
        let hdr = unsafe { ptr::read_unaligned(p.cast::<u16>()) };
        let sb = hdr & 0xC000;
        if sb == 0x8000 {
            unsafe { *out = ((hdr & 0x1F80) >> 7) as c_int };
            return SiftStatus::Ok;
        }
        if sb != 0xC000 {
            unsafe { *out = (hdr & 0x3FFF) as c_int };
            return SiftStatus::Ok;
        }
    }
    let mut c = CpgCall::default().i(0, 0).p(0, num as *mut c_void);
    let st = unsafe { sh_op(7, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.i[1] as c_int };
    }
    st
}

pub(crate) unsafe fn sift_r3_numeric_float8(
    num: *const c_void,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 1).p(0, num as *mut c_void);
    let st = unsafe { sh_op(7, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.d[0] };
    }
    st
}

pub(crate) unsafe fn sift_r3_numeric_out(
    num: *const c_void,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 2).p(0, num as *mut c_void);
    let st = unsafe { sh_op(7, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[1].cast() };
    }
    st
}
