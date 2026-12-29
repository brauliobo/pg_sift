pub(super) use crate::am::index_options::SIFT_COL_PRESENT_NULLABLE;
use crate::leaves::values;
use crate::shred::abi::PayFn;
#[cfg(feature = "testing")]
pub use crate::shred::jsonb_values::sift_r3_recheck_init_fmgr;
use crate::shred::pg::CR3JsonbVal;
pub(super) use crate::{
    shred::abi::SIFT_SHRED_MAP, shred::abi::SIFT_SHRED_NO_KEY, shred::abi::SIFT_SHRED_SKIP,
    shred::abi::SIFT_SHRED_STOP,
};
pub use crate::{
    shred::jsonb_values::col_shred_create_try,
    shred::jsonb_values::sift_flip7_jsonb_desc_attr_info,
    shred::jsonb_values::sift_flip7_jsonb_doc_group_info,
    shred::jsonb_values::sift_flip7_jsonb_doc_group_key,
    shred::jsonb_values::sift_flip7_jsonb_doc_pay,
    shred::jsonb_values::sift_flip7_jsonb_doc_slot,
    shred::jsonb_values::sift_flip7_jsonb_index_desc,
    shred::jsonb_values::sift_flip7_jsonb_present_mask,
    shred::jsonb_values::sift_flip7_jsonb_shred_ensure,
    shred::jsonb_values::sift_flip7_jsonb_shred_set_pay_fn,
    shred::jsonb_values::sift_flip7_jsonb_spec_col,
    shred::jsonb_values::sift_flip7_jsonb_spec_group,
    shred::jsonb_values::sift_flip7_jsonb_spec_parse,
    shred::jsonb_values::sift_r3_arr_iter_begin,
    shred::jsonb_values::sift_r3_arr_iter_end,
    shred::jsonb_values::sift_r3_arr_iter_next,
    shred::jsonb_values::sift_r3_int8_out,
    shred::jsonb_values::sift_r3_recheck_format_type,
    shred::jsonb_values::sift_r3_recheck_input_call_safe,
    shred::jsonb_values::sift_r3_recheck_json_null_cast_raises,
    shred::jsonb_values::sift_r3_recheck_numeric_int8,
    shred::jsonb_values::sift_r3_recheck_save_error,
    shred::jsonb_values::sift_r3_recheck_value_text,
    shred::jsonb_values::{SiftFlip7JsonbShredRowFillArgs, sift_flip7_jsonb_shred_row_fill},
};
pub(super) use crate::{
    shred::pg::JBV_BINARY, shred::pg::JBV_BOOL, shred::pg::JBV_NULL, shred::pg::JBV_NUMERIC,
    shred::pg::JBV_STRING,
};
pub(super) use crate::{
    suggest_walk::WJB_BEGIN_ARRAY, suggest_walk::WJB_BEGIN_OBJECT, suggest_walk::WJB_DONE,
    suggest_walk::WJB_ELEM, suggest_walk::WJB_END_ARRAY, suggest_walk::WJB_END_OBJECT,
    suggest_walk::WJB_KEY, suggest_walk::WJB_VALUE,
};
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::NumericData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
pub(super) const SIFT_SHRED_RECHECK_ELEMS: u32 = 16_777_216;
pub(super) const SIFT_SHRED_RECHECK_BYTES: u32 = 268_435_456;
pub(super) const SIFT_COL_PRESENT_NONE: c_int = 1;
unsafe extern "C" {
    pub fn sift_shred_pay_jsonb(ev: *const c_void, len: *mut u32) -> *const c_char;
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
pub unsafe fn sift_r3_shred_ctx_create(
    parent: *mut HostMemCtx,
    _name: *const c_char,
    cached: bool,
    small: bool,
    out: &mut *mut HostMemCtx,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    *out = ptr::null_mut();
    let mut c_res = ptr::null_mut();
    let st =
        unsafe { values::sift_cm_shred_ctx_create(small, parent.cast(), cached, &mut c_res, err) };
    if st == SiftStatus::Ok {
        *out = c_res.cast();
    }
    st
}
pub unsafe fn sift_r3_shred_ctx_delete(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        let mut eb = SiftErrBuf::default();
        let _ = unsafe { crate::pg_prim::sift_host_pg_mcxt_delete(cx, &mut eb) };
    }
}
pub unsafe fn sift_r3_memctx_reset(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        let mut eb = SiftErrBuf::default();
        let _ = unsafe { crate::pg_prim::sift_host_pg_mcxt_reset(cx, &mut eb) };
    }
}
pub unsafe fn sift_r3_shred_call_pay_fn(
    pay_fn: PayFn,
    ev: *const c_void,
    len_out: &mut u32,
    bytes_out: &mut *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    *len_out = 0;
    *bytes_out = ptr::null();
    let c_p0: *mut c_void;
    let c_p1: *mut c_void;
    let mut c_p2 = ptr::null_mut();
    let mut c_u0: u64 = 0;
    (c_p0, c_p1) = ((pay_fn as *mut u8).cast(), ev.cast_mut());
    let st = unsafe { values::sift_cm_shred_call_pay_fn(c_p0, c_p1, &mut c_p2, &mut c_u0, err) };
    if st == SiftStatus::Ok {
        (*bytes_out, *len_out) = (c_p2.cast(), c_u0 as u32);
    }
    st
}
#[inline]
pub(super) unsafe fn write_jbv(jbv_buf: *mut c_void, ty: c_int, a: usize, b: usize, c: u8) {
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
                    ty: JBV_STRING,
                    boolean: false,
                    ptr: p.cast(),
                    len: len as i32,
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
                    ty: JBV_NUMERIC,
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
                    ty: JBV_BOOL,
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
                    ty: JBV_NULL,
                    boolean: false,
                    ptr: ptr::null(),
                    len: 0,
                };
            }
            true
        }
        JENTRY_ISCONTAINER => {
            let al = (off + 3) & !3;
            let bl = (len - (al - off)) as i32;
            let p = unsafe { data.add(al as usize) };
            unsafe {
                write_jbv(jbv_buf, JBV_BINARY, p as usize, bl as usize, 0);
                *out = CR3JsonbVal {
                    ty: JBV_BINARY,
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
pub unsafe fn sift_r3_jb_root_info(
    jb: *const c_void,
    is_scalar: &mut bool,
    cont_out: &mut *const c_void,
    cont_len_out: &mut c_int,
) {
    let vl_hdr = unsafe { *jb.cast::<u32>() };
    let varsize = (vl_hdr >> 2) as i32;
    let cont = unsafe { jb.cast::<u8>().add(4) };
    let jc_hdr = unsafe { *cont.cast::<u32>() };
    *is_scalar = (jc_hdr & JB_FSCALAR) != 0;
    *cont_out = cont.cast();
    *cont_len_out = varsize - 4;
}
pub unsafe fn sift_r3_jb_container_size(cont: *const c_void) -> u32 {
    unsafe { *cont.cast::<u32>() & JB_CMASK }
}
pub unsafe fn sift_r3_jb_container_is_array(cont: *const c_void) -> bool {
    unsafe { (*cont.cast::<u32>() & JB_FARRAY) != 0 }
}
pub unsafe fn sift_r3_jb_init_binary_val(jbv_buf: *mut c_void, cont: *const c_void, len: c_int) {
    unsafe { write_jbv(jbv_buf, JBV_BINARY, cont as usize, len as usize, 0) };
}
pub unsafe fn sift_r3_jb_get_key(
    cont: *const c_void,
    key: *const c_char,
    len: c_int,
    jbv_buf: *mut c_void,
    out: *mut CR3JsonbVal,
    found_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *found_out = false;
        let hdr = *cont.cast::<u32>();
        if (hdr & JB_FOBJECT) != 0 {
            let n = hdr & JB_CMASK;
            if n == 0 {
                return SiftStatus::Ok;
            }
            let ch = cont.cast::<u32>().add(1);
            let data = ch.add((2 * n) as usize).cast::<u8>();
            let (mut lo, mut hi) = (0u32, n);
            let kslice = core::slice::from_raw_parts(key.cast::<u8>(), len as usize);
            while lo < hi {
                let mid = lo + ((hi - lo) >> 1);
                let je = *ch.add(mid as usize);
                let off = fast_jb_off(ch, mid);
                let kl = if (je & JENTRY_HAS_OFF) != 0 {
                    (je & JENTRY_OFFLENMASK).wrapping_sub(off)
                } else {
                    je & JENTRY_OFFLENMASK
                };
                let cmp = if kl != len as u32 {
                    kl.cmp(&(len as u32))
                } else {
                    core::slice::from_raw_parts(data.add(off as usize), len as usize).cmp(kslice)
                };
                match cmp {
                    core::cmp::Ordering::Equal => {
                        let voff = fast_jb_off(ch, n + mid);
                        if fast_jb_fill(*ch.add((n + mid) as usize), data, voff, jbv_buf, out) {
                            *found_out = true;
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
        let mut c_res: bool = false;
        let st = values::sift_cm_jb_get_key(
            (cont as *mut u8).cast(),
            (key as *mut u8).cast(),
            len as i64,
            jbv_buf,
            out.cast(),
            &mut c_res,
            err,
        );
        if st == SiftStatus::Ok {
            *found_out = c_res;
        }
        st
    }
}
pub unsafe fn sift_r3_jb_iter_init(
    cont: *const c_void,
    it_out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *it_out = ptr::null_mut();
        let hdr = *cont.cast::<u32>();
        let is_obj = (hdr & JB_FOBJECT) != 0;
        let is_arr = (hdr & JB_FARRAY) != 0;
        if is_obj || is_arr {
            let pooled: *mut u8 = FAST_JB_BUSY.with(|busy| {
                let fm = !busy.get();
                if fm == 0 {
                    return ptr::null_mut();
                }
                let slot = fm.trailing_zeros() as usize;
                busy.set(busy.get() | (1u32 << slot));
                FAST_JB_POOL.with(|pool| {
                    let fi = &mut (*pool.get())[slot];
                    let n = hdr & JB_CMASK;
                    let ch = cont.cast::<u32>().add(1);
                    *fi = FastJbIter {
                        children: ch,
                        data: ch
                            .add((if is_obj { 2 * n } else { n }) as usize)
                            .cast::<u8>(),
                        n,
                        idx: 0,
                        key_off: 0,
                        val_off: if is_obj { fast_jb_off(ch, n) } else { 0 },
                        state: if is_obj {
                            JBI_OBJECT_START
                        } else {
                            JBI_ARRAY_START
                        },
                        is_scalar: !is_obj && (hdr & JB_FSCALAR) != 0,
                    };
                    core::ptr::from_mut(fi).cast()
                })
            });
            if !pooled.is_null() {
                *it_out = pooled.cast();
                return SiftStatus::Ok;
            }
        }
        let mut c_res = ptr::null_mut();
        let st = values::sift_cm_jb_iter_init((cont as *mut u8).cast(), &mut c_res, err);
        if st == SiftStatus::Ok {
            *it_out = c_res;
        }
        st
    }
}
#[inline]
pub(super) fn fast_jb_slot(raw: *mut u8) -> Option<usize> {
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
pub unsafe fn sift_r3_jb_iter_next(
    it_io: *mut *mut c_void,
    jbv_buf: *mut c_void,
    out: *mut CR3JsonbVal,
    tok_out: *mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let raw = unsafe { *it_io };
    if !raw.is_null() {
        if let Some(slot) = fast_jb_slot(raw.cast()) {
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
                            ty: JBV_STRING,
                            boolean: false,
                            ptr: p.cast(),
                            len: len as i32,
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
    let mut c_res: i64 = 0;
    let st =
        unsafe { values::sift_cm_jb_iter_next(it_io.cast(), jbv_buf, out.cast(), &mut c_res, err) };
    if st == SiftStatus::Ok {
        unsafe { *tok_out = c_res as i32 };
    }
    st
}
pub unsafe fn sift_r3_jb_iter_free(it: *mut c_void) {
    if it.is_null() {
        return;
    }
    if let Some(slot) = fast_jb_slot(it.cast()) {
        FAST_JB_BUSY.with(|b| b.set(b.get() & !(1u32 << slot)));
    } else if !it.is_null() {
        unsafe { crate::pg_prim::sift_cpg_pfree(it) };
    }
}
pub unsafe fn sift_r3_numeric_scale(
    num: *const c_void,
    out: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let b0 = unsafe { *num.cast::<u8>() };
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
            *out = i32::from((hdr & 0x1F80) >> 7);
            return SiftStatus::Ok;
        }
        if sb != 0xC000 {
            *out = i32::from(hdr & 0x3FFF);
            return SiftStatus::Ok;
        }
    }
    let mut c_res: i64 = 0;
    let st = unsafe { values::sift_cm_numeric_scale((num as *mut u8).cast(), &mut c_res, err) };
    if st == SiftStatus::Ok {
        *out = c_res as i32;
    }
    st
}
#[inline]
pub unsafe fn sift_r3_check_stack_depth(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::pg_prim::pg_try_eb(err, || sift_pg_base::pg::externs::check_stack_depth()) }
}
sift_pg_base::pg_status! {
    pub fn sift_r3_numeric_float8(num: *const NumericData, out: *mut f64);
    pub fn sift_r3_numeric_out(num: *const NumericData, out: *mut *mut c_char);
}
unsafe extern "C" {
    pub fn sift_r3_shred_limit(which: c_int, def: u32) -> u32;
}
