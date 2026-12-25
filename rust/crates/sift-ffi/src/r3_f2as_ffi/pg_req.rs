//! Shared `SiftF2AsPgReq` request struct, C leaf dispatch imports (`sift_f2as_pg_op`
//! and `sift_f2as_pg_ext_op`), pointer-offset helpers, and C->Rust callback router
//! for `r3_f2as_ffi`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_f2_pc_ffi::pg_rs_call;

#[repr(C)]
#[derive(Copy, Clone)]
pub struct SiftF2AsPgReq {
    pub p: [*mut c_void; 12],
    pub u64s: [u64; 6],
    pub i64s: [i64; 4],
    pub f64s: [f64; 4],
    pub u32s: [u32; 6],
    pub i32s: [i32; 6],
    pub b: [bool; 6],
}

impl Default for SiftF2AsPgReq {
    #[inline]
    fn default() -> Self {
        Self {
            p: [ptr::null_mut(); 12],
            u64s: [0; 6],
            i64s: [0; 4],
            f64s: [0.0; 4],
            u32s: [0; 6],
            i32s: [0; 6],
            b: [false; 6],
        }
    }
}

impl SiftF2AsPgReq {
    #[inline]
    pub fn sub(s: i32) -> Self {
        let mut r = Self::default();
        r.i32s[0] = s;
        r
    }
    #[inline]
    pub fn p(mut self, idx: usize, v: *mut c_void) -> Self {
        self.p[idx] = v;
        self
    }
    #[inline]
    pub fn ps(mut self, ptrs: &[*mut c_void]) -> Self {
        for (i, &v) in ptrs.iter().enumerate() {
            self.p[i] = v;
        }
        self
    }
    #[inline]
    pub fn i(mut self, idx: usize, v: i32) -> Self {
        self.i32s[idx] = v;
        self
    }
    #[inline]
    pub fn u(mut self, idx: usize, v: u32) -> Self {
        self.u32s[idx] = v;
        self
    }
    #[inline]
    pub fn u64v(mut self, idx: usize, v: u64) -> Self {
        self.u64s[idx] = v;
        self
    }
    #[inline]
    pub fn i64v(mut self, idx: usize, v: i64) -> Self {
        self.i64s[idx] = v;
        self
    }
    #[inline]
    pub fn f64v(mut self, idx: usize, v: f64) -> Self {
        self.f64s[idx] = v;
        self
    }
    #[inline]
    pub fn b(mut self, idx: usize, v: bool) -> Self {
        self.b[idx] = v;
        self
    }
}

unsafe extern "C" {
    pub(crate) fn sift_f2as_pg_op(
        op: u32,
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_pg_ext_op(
        op: u32,
        r: *mut SiftF2AsPgReq,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2as_pg_phase(which: c_int);
}

#[inline]
pub(crate) unsafe fn f2_op_err(op: u32, r: &mut SiftF2AsPgReq, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_f2as_pg_op(op, r, err) }
}

#[inline]
pub(crate) unsafe fn f2_ext_err(
    op: u32,
    r: &mut SiftF2AsPgReq,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_f2as_pg_ext_op(op, r, err) }
}

#[inline]
pub(crate) unsafe fn f2_op_pg(op: u32, r: &mut SiftF2AsPgReq) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_f2as_pg_op(op, r, eb)) };
}

#[inline]
pub(crate) unsafe fn f2_ext_pg(op: u32, r: &mut SiftF2AsPgReq) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_f2as_pg_ext_op(op, r, eb)) };
}

#[inline]
pub(crate) unsafe fn rd_off<T: Copy>(base: *const c_void, off: usize) -> T {
    unsafe { ptr::read(base.cast::<u8>().add(off).cast::<T>()) }
}

#[inline]
pub(crate) unsafe fn wr_off<T>(base: *mut c_void, off: usize, val: T) {
    unsafe { ptr::write(base.cast::<u8>().add(off).cast::<T>(), val) };
}

#[inline]
pub(crate) unsafe fn ptr_off(base: *const c_void, off: usize) -> *const c_void {
    unsafe { base.cast::<u8>().add(off).cast::<c_void>() }
}

#[inline]
pub(crate) unsafe fn ptr_off_mut(base: *mut c_void, off: usize) -> *mut c_void {
    unsafe { base.cast::<u8>().add(off).cast::<c_void>() }
}

pub(crate) unsafe fn cbs_main() -> [*mut c_void; 12] {
    let mut r = SiftF2AsPgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s[0] = 4;
    let _ = unsafe { f2_op_err(2, &mut r, &mut eb) };
    r.p
}

pub(crate) unsafe fn cbs_main2() -> [*mut c_void; 12] {
    let mut r = SiftF2AsPgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s[0] = 5;
    let _ = unsafe { f2_op_err(2, &mut r, &mut eb) };
    r.p
}

pub(crate) unsafe fn cbs_ext() -> SiftF2AsPgReq {
    let mut r = SiftF2AsPgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s[0] = 9;
    let _ = unsafe { f2_ext_err(2, &mut r, &mut eb) };
    r
}

pub(crate) unsafe fn f2_palloc_in(
    cx: *mut c_void,
    bytes: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = 2;
    r.p[0] = cx;
    r.u64s[0] = bytes.max(1) as u64;
    r.b[0] = zero;
    let _ = unsafe { f2_op_err(0, &mut r, err) };
    r.p[1]
}

pub(crate) unsafe fn f2_palloc_aligned(
    cx: *mut c_void,
    bytes: usize,
    align: usize,
    flags: u32,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = 3;
    r.p[0] = cx;
    r.u64s[0] = bytes.max(1) as u64;
    r.u64s[1] = align as u64;
    r.u32s[0] = flags;
    let _ = unsafe { f2_op_err(0, &mut r, err) };
    r.p[1]
}

pub(crate) unsafe fn f2_mcxt_switch(cx: *mut c_void) -> *mut c_void {
    let mut r = SiftF2AsPgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s[0] = 0;
    r.p[0] = cx;
    let _ = unsafe { f2_op_err(0, &mut r, &mut eb) };
    r.p[1]
}

pub(crate) unsafe fn f2_cur_mcxt() -> *mut c_void {
    let mut r = SiftF2AsPgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s[0] = 9;
    let _ = unsafe { f2_op_err(0, &mut r, &mut eb) };
    r.p[0]
}

pub(crate) unsafe fn f2_mcxt_create(
    kind: i32,
    parent: *mut c_void,
    name: &'static core::ffi::CStr,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = kind;
    r.p[0] = parent;
    r.p[1] = name.as_ptr().cast_mut().cast();
    let _ = unsafe { f2_op_err(0, &mut r, err) };
    r.p[2]
}

/* ---- Compact typed request helpers (avoid repetitive SiftF2AsPgReq boilerplate) ---- */

#[inline]
pub(crate) unsafe fn f2_op1(
    op: u32,
    sub: i32,
    p0: *mut c_void,
    err: *mut SiftErrBuf,
) -> (SiftStatus, SiftF2AsPgReq) {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = sub;
    r.p[0] = p0;
    let st = unsafe { f2_op_err(op, &mut r, err) };
    (st, r)
}

#[inline]
pub(crate) unsafe fn f2_op2(
    op: u32,
    sub: i32,
    p0: *mut c_void,
    p1: *mut c_void,
    err: *mut SiftErrBuf,
) -> (SiftStatus, SiftF2AsPgReq) {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = sub;
    r.p[0] = p0;
    r.p[1] = p1;
    let st = unsafe { f2_op_err(op, &mut r, err) };
    (st, r)
}

#[inline]
pub(crate) unsafe fn f2_ext1(
    op: u32,
    sub: i32,
    p0: *mut c_void,
    err: *mut SiftErrBuf,
) -> (SiftStatus, SiftF2AsPgReq) {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = sub;
    r.p[0] = p0;
    let st = unsafe { f2_ext_err(op, &mut r, err) };
    (st, r)
}

#[inline]
pub(crate) unsafe fn f2_ext2(
    op: u32,
    sub: i32,
    p0: *mut c_void,
    p1: *mut c_void,
    err: *mut SiftErrBuf,
) -> (SiftStatus, SiftF2AsPgReq) {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = sub;
    r.p[0] = p0;
    r.p[1] = p1;
    let st = unsafe { f2_ext_err(op, &mut r, err) };
    (st, r)
}

#[inline]
pub(crate) unsafe fn f2_rel_open(
    kind: i32,
    oid: u32,
    lock: i32,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = lock;
    r.i32s[2] = kind;
    r.u32s[0] = oid;
    if unsafe { f2_op_err(2, &mut r, err) } == SiftStatus::Ok {
        r.p[0]
    } else {
        ptr::null_mut()
    }
}

#[inline]
pub(crate) unsafe fn f2_rel_close(
    kind: i32,
    rel: *mut c_void,
    lock: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = lock;
    r.i32s[2] = kind;
    r.p[0] = rel;
    unsafe { f2_op_err(2, &mut r, err) }
}

#[inline]
pub(crate) unsafe fn f2_rel_fields(
    rel: *mut c_void,
    with_blks: bool,
    err: *mut SiftErrBuf,
) -> (SiftStatus, SiftF2AsPgReq) {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = 3;
    r.b[0] = with_blks;
    r.p[0] = rel;
    let st = unsafe { f2_op_err(2, &mut r, err) };
    (st, r)
}

#[inline]
pub(crate) unsafe fn f2_attr_info(
    td: *mut c_void,
    idx: c_int,
    err: *mut SiftErrBuf,
) -> (SiftStatus, SiftF2AsPgReq) {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = 11;
    r.i32s[1] = idx;
    r.p[0] = td;
    let st = unsafe { f2_ext_err(0, &mut r, err) };
    (st, r)
}

#[inline]
pub(crate) unsafe fn f2_slot_op(slot: *mut c_void, sub: i32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = 5;
    r.i32s[1] = sub;
    r.p[0] = slot;
    unsafe { f2_ext_err(0, &mut r, err) }
}

#[inline]
pub(crate) unsafe fn f2_type_oid(sub: i32, u0: u32, p0: *mut c_void, err: *mut SiftErrBuf) -> u32 {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = 0;
    r.i32s[1] = sub;
    r.u32s[0] = u0;
    r.p[0] = p0;
    let _ = unsafe { f2_ext_err(5, &mut r, err) };
    r.u32s[1]
}

#[inline]
pub(crate) unsafe fn f2_op_strat(opno: u32, opf: u32, err: *mut SiftErrBuf) -> c_int {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = 1;
    r.u32s[0] = opno;
    r.u32s[1] = opf;
    let _ = unsafe { f2_ext_err(5, &mut r, err) };
    r.i32s[1]
}

#[inline]
pub(crate) unsafe fn f2_cat_name(
    sub: i32,
    u0: u32,
    i2: c_int,
    p0: *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = 10;
    r.i32s[1] = sub;
    r.u32s[0] = u0;
    r.i32s[2] = i2;
    r.p[0] = p0;
    let _ = unsafe { f2_ext_err(5, &mut r, err) };
    r.p[1]
}

#[inline]
pub(crate) unsafe fn f2_pred_implied(
    clause: *mut c_void,
    pred: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = 7;
    r.p[0] = clause;
    r.p[1] = pred;
    unsafe { f2_ext_err(7, &mut r, err) == SiftStatus::Ok && r.b[0] }
}

#[inline]
pub(crate) unsafe fn f2_open_and_op3(
    oid: u32,
    sub: i32,
    err: *mut SiftErrBuf,
) -> Option<(*mut c_void, *mut c_void)> {
    let rel = unsafe { f2_rel_open(0, oid, 1, err) };
    if rel.is_null() {
        return None;
    }
    let (st, r) = unsafe { f2_op1(3, sub, rel, err) };
    if st != SiftStatus::Ok {
        return None;
    }
    Some((rel, r.p[1]))
}

#[inline]
pub(crate) unsafe fn f2_err_msg(
    code: i32,
    msg: &std::ffi::CStr,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut er = SiftF2AsPgReq::sub(0)
        .i(1, code)
        .p(0, msg.as_ptr().cast_mut().cast());
    unsafe { f2_ext_err(10, &mut er, err) }
}

pub(crate) unsafe fn f2_pstrdup(
    cx: *mut c_void,
    s: *const c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2AsPgReq::default();
    r.i32s[0] = 8;
    r.p[0] = cx;
    r.p[2] = s.cast_mut();
    let _ = unsafe { f2_op_err(0, &mut r, err) };
    r.p[1]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_cb_dispatch(
    id: u32,
    a: *mut c_void,
    b: *mut c_void,
    c: *mut c_void,
    d: *mut c_void,
    u: u64,
) {
    unsafe {
        match id {
            0 => super::migrated_host_proj::f2as_excl_rest_sink_rs(a, b),
            1 => super::migrated_preagg_ord::f2as_hybrid_sink_rs(a, b),
            2 => super::migrated_host_proj::f2as_excl_store_unit_rs(
                a,
                b,
                c,
                d,
                u as usize as *const c_void,
            ),
            3 => super::migrated_preagg_ord::f2as_ord_release_rs(a),
            4 => super::migrated_preagg_ord::f2as_pin_slot_release_rs(a),
            5 => super::migrated_preagg_ord::f2as_table_par_done_rs(a),
            6 => super::migrated_preagg_ord::f2as_sort_put_key_rs(a, u),
            7 => super::migrated_qual_store::f2as_proj_pick_cb_rs(a),
            8 => super::migrated_qual_store::f2as_proj_src_cb_rs(a),
            _ => {}
        }
    }
}
