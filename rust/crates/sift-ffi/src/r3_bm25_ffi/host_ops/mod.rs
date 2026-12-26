//! Portable Rust wrappers over `sift_bm25_host_op` (`src/host_pg/bm25_pg_b.c`),
//! replacing the former 240+ individual C leaf functions across `bm25_host*.c`.

pub mod eval_ops;
pub mod io_ops;
pub mod live_ops;
pub mod par_ops;
pub mod seg_ops;
pub mod stats;

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_TERM_BYTES;

use crate::flip1_bm25::SiftTermInfo;
use crate::r3_bm25_ffi::host::set_err;

/// C-ABI call frame matching `Bm25HostCall` in `src/host_pg/bm25_pg_b.c`.
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct Bm25HostCall {
    pub p: [*mut c_void; 8],
    pub i: [i64; 8],
    pub u: [u64; 8],
    pub f: [f64; 4],
    pub b: [bool; 4],
}

impl Bm25HostCall {
    #[inline]
    pub(crate) const fn zeroed() -> Self {
        Self {
            p: [ptr::null_mut(); 8],
            i: [0; 8],
            u: [0; 8],
            f: [0.0; 4],
            b: [false; 4],
        }
    }
}

unsafe extern "C" {
    pub(crate) fn sift_bm25_host_op(
        op: i32,
        c: *mut Bm25HostCall,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn r3_host_try(
        cb: unsafe extern "C" fn(*mut c_void),
        ctx: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn r3_host_check_interrupts(err: *mut SiftErrBuf) -> SiftStatus;
    pub fn r3_raise_err(st: SiftStatus, err: *const SiftErrBuf) -> !;
    pub fn bm25_raise(st: SiftStatus, err: *const SiftErrBuf) -> !;
    pub fn sift_codec_corrupt(what: *const c_char) -> !;
    pub fn rs_register_drop(
        mcxt: *mut c_void,
        ptr: *mut c_void,
        drop_fn: unsafe extern "C" fn(*mut c_void),
    );
    pub fn rs_register_drop_handle(
        mcxt: *mut c_void,
        ptr: *mut c_void,
        drop_fn: unsafe extern "C" fn(*mut c_void),
    ) -> *mut c_void;
    pub fn rs_drop_handle_now(handle: *mut c_void);
    pub fn rs_disarm_drop_handle(handle: *mut c_void);
}

#[inline]
pub(crate) unsafe fn host_try_val<T, F: FnMut() -> T>(
    err: *mut SiftErrBuf,
    f: F,
) -> (SiftStatus, Option<T>) {
    struct Ctx<F, T> {
        f: F,
        out: core::mem::MaybeUninit<T>,
    }
    unsafe extern "C" fn tramp<F: FnMut() -> T, T>(p: *mut c_void) {
        let c = unsafe { &mut *(p.cast::<Ctx<F, T>>()) };
        let v = (c.f)();
        c.out.write(v);
    }
    let mut ctx = Ctx {
        f,
        out: core::mem::MaybeUninit::uninit(),
    };
    let st = unsafe { r3_host_try(tramp::<F, T>, (&raw mut ctx).cast::<c_void>(), err) };
    if st == SiftStatus::Ok {
        (st, Some(unsafe { ctx.out.assume_init() }))
    } else {
        (st, None)
    }
}

#[inline]
pub(crate) unsafe fn host_try_void(err: *mut SiftErrBuf, mut f: impl FnMut()) -> SiftStatus {
    unsafe { host_try_val(err, || f()).0 }
}

#[inline]
pub(crate) unsafe fn host_try_out<T>(
    out: *mut T,
    err: *mut SiftErrBuf,
    f: impl FnMut() -> T,
) -> SiftStatus {
    let (st, val) = unsafe { host_try_val(err, f) };
    if let Some(v) = val {
        unsafe { *out = v };
    }
    st
}

#[inline]
pub(crate) unsafe fn call_op(
    op: i32,
    sub: i64,
    fill: impl FnOnce(&mut Bm25HostCall),
    err: *mut SiftErrBuf,
) -> (SiftStatus, Bm25HostCall) {
    let mut c = Bm25HostCall::zeroed();
    c.i[0] = sub;
    fill(&mut c);
    // SAFETY: `sift_bm25_host_op` guards all host calls under `R3_TRY_BEGIN`.
    let st = unsafe { sift_bm25_host_op(op, &raw mut c, err) };
    (st, c)
}

#[inline]
pub(crate) unsafe fn call_op_ok(
    op: i32,
    sub: i64,
    fill: impl FnOnce(&mut Bm25HostCall),
) -> Bm25HostCall {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to `call_op`.
    let (_, c) = unsafe { call_op(op, sub, fill, &raw mut eb) };
    c
}

/* ---- MemoryContext & allocation wrappers (op 0..3) ---- */

#[inline]
pub(crate) unsafe fn r3_host_mcxt_current() -> *mut c_void {
    unsafe { call_op_ok(0, 0, |_| {}) }.p[0]
}

#[inline]
pub(crate) unsafe fn r3_host_mcxt_switch(cx: *mut c_void) -> *mut c_void {
    unsafe { call_op_ok(0, 1, |c| c.p[0] = cx) }.p[0]
}

#[inline]
pub(crate) unsafe fn r3_host_mcxt_create(
    parent: *mut c_void,
    name: *const c_char,
    small: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe {
        call_op(
            0,
            2,
            |c| {
                c.p[0] = parent;
                c.p[1] = name.cast_mut().cast();
                c.b[0] = small;
            },
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[0] };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_host_mcxt_reset(cx: *mut c_void) {
    let _ = unsafe { call_op_ok(0, 3, |c| c.p[0] = cx) };
}

#[inline]
pub(crate) unsafe fn r3_host_mcxt_delete(cx: *mut c_void) {
    let _ = unsafe { call_op_ok(0, 4, |c| c.p[0] = cx) };
}

#[inline]
pub(crate) unsafe fn r3_host_chunk_mcxt(ptr: *mut c_void) -> *mut c_void {
    unsafe { call_op_ok(0, 5, |c| c.p[0] = ptr) }.p[0]
}

#[inline]
pub(crate) unsafe fn r3_host_mcxt_allocated(cx: *mut c_void) -> usize {
    unsafe { call_op_ok(0, 6, |c| c.p[0] = cx) }.u[0] as usize
}

#[inline]
pub(crate) unsafe fn r3_host_mem_chunk_space(ptr: *mut c_void) -> usize {
    unsafe { call_op_ok(0, 7, |c| c.p[0] = ptr) }.u[0] as usize
}

#[inline]
pub(crate) unsafe fn r3_host_alloc(
    cx: *mut c_void,
    bytes: usize,
    zero: bool,
    huge: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe {
        call_op(
            1,
            0,
            |c| {
                c.p[0] = cx;
                c.u[0] = bytes as u64;
                c.b[0] = zero;
                c.b[1] = huge;
            },
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[0] };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_host_alloc_aligned(
    cx: *mut c_void,
    bytes: usize,
    align: usize,
    zero: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe {
        call_op(
            1,
            1,
            |c| {
                c.p[0] = cx;
                c.u[0] = bytes as u64;
                c.u[1] = align as u64;
                c.b[0] = zero;
            },
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[0] };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_host_repalloc(
    ptr: *mut c_void,
    bytes: usize,
    huge: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe {
        call_op(
            1,
            2,
            |c| {
                c.p[0] = ptr;
                c.u[0] = bytes as u64;
                c.b[0] = huge;
            },
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[0] };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_host_pfree(ptr: *mut c_void) {
    if !ptr.is_null() {
        let _ = unsafe { call_op_ok(1, 3, |c| c.p[0] = ptr) };
    }
}

#[inline]
pub(crate) unsafe fn r3_host_inv_check_reserve(
    parent: *mut c_void,
    build_limit: usize,
    bytes: usize,
    rs_live: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            2,
            0,
            |c| {
                c.p[0] = parent;
                c.u[0] = build_limit as u64;
                c.u[1] = bytes as u64;
                c.u[2] = rs_live as u64;
            },
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_host_check_stack(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { call_op(3, 0, |_| {}, err).0 }
}

#[inline]
pub(crate) unsafe fn r3_host_mem_sample() {
    let _ = unsafe { call_op_ok(3, 1, |_| {}) };
}

/* ---- Text, float, regex, encoding, TS, options, callback wrappers (op 10..14) ---- */

#[inline]
pub(crate) unsafe fn r3_pos_text_slice(
    doc: *const c_void,
    ptr_out: *mut *const c_char,
    len_out: *mut c_int,
) {
    let c = unsafe { call_op_ok(10, 0, |c| c.p[0] = doc.cast_mut()) };
    unsafe {
        *ptr_out = c.p[1].cast();
        *len_out = c.i[0] as c_int;
    }
}

#[inline]
pub(crate) unsafe fn sift_bm25_host_float_shortest(f: f32, buf: *mut c_char) {
    let _ = unsafe {
        call_op_ok(11, 0, |c| {
            c.f[0] = f64::from(f);
            c.p[0] = buf.cast();
        })
    };
}

unsafe fn compile_one_regex(
    pat: &[u8],
    loc: c_int,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, bool), SiftStatus> {
    let mut rmsg = [0u8; 128];
    let (st, c) = unsafe {
        call_op(
            12,
            0,
            |c| {
                c.p[0] = pat.as_ptr().cast_mut().cast();
                c.i[1] = pat.len() as i64;
                c.p[2] = rmsg.as_mut_ptr().cast();
                c.u[0] = rmsg.len() as u64;
            },
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if c.i[2] != 0 {
        // SAFETY: `pg_regerror` writes a NUL-terminated string into `rmsg`.
        let rstr = unsafe { CStr::from_ptr(rmsg.as_ptr().cast()) }
            .to_str()
            .unwrap_or("invalid regex");
        let full = format!("sift query: invalid regular expression: {rstr} at position {loc}");
        return Err(set_err(err, SiftStatus::ErrSyntax, &full));
    }
    Ok((c.p[1], c.b[1]))
}

/// Anchors and compiles a BM25 query regex in Rust, delegating only raw `pg_regcomp`/`pg_regprefix`/`pg_regfree` to C.
pub(crate) unsafe fn sift_bm25_host_regex_compile(
    pat: *const c_char,
    len: c_int,
    loc: c_int,
    out_re: *mut *mut c_void,
    out_nothing: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_re = ptr::null_mut();
        *out_nothing = false;
    }
    let slice = unsafe { crate::guard::opt_slice(pat.cast::<u8>(), len.max(0) as usize) };
    let (raw_re, backref) = match unsafe { compile_one_regex(slice, loc, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let _ = unsafe { call_op_ok(12, 3, |c| c.p[0] = raw_re) };
    if backref {
        let full = format!(
            "sift query: back-references are not supported in a regular expression at position {loc}"
        );
        return set_err(err, SiftStatus::ErrSyntax, &full);
    }
    let mut opt = 0usize;
    if slice.len() >= 2 && slice[0] == b'(' && slice[1] == b'?' {
        let mut k = 2;
        while k < slice.len() && b"cimnpstw".contains(&slice[k]) {
            k += 1;
        }
        if k < slice.len() && slice[k] == b')' {
            opt = k + 1;
        }
    }
    let mut anchored = Vec::with_capacity(slice.len() + 7);
    anchored.extend_from_slice(&slice[..opt]);
    anchored.extend_from_slice(b"^(?:");
    anchored.extend_from_slice(&slice[opt..]);
    anchored.extend_from_slice(b")$");
    let (re, _) = match unsafe { compile_one_regex(&anchored, loc, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let (pst, pc) = unsafe { call_op(12, 1, |c| c.p[0] = re, err) };
    if pst != SiftStatus::Ok {
        let _ = unsafe { call_op_ok(12, 3, |c| c.p[0] = re) };
        return pst;
    }
    if pc.b[0] {
        unsafe { r3_host_pfree(pc.p[1]) };
        if (pc.i[2] as usize) > SIFT_MAX_TERM_BYTES {
            let _ = unsafe { call_op_ok(12, 3, |c| c.p[0] = re) };
            unsafe { *out_nothing = true };
            return SiftStatus::Ok;
        }
    }
    let (rst, _) = unsafe { call_op(12, 4, |c| c.p[0] = re, err) };
    if rst != SiftStatus::Ok {
        let _ = unsafe { call_op_ok(12, 3, |c| c.p[0] = re) };
        return rst;
    }
    unsafe { *out_re = re };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_bm25_host_regex_exec(
    re_ptr: *mut c_void,
    s: *const c_char,
    len: c_int,
    out_match: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if re_ptr.is_null() {
        unsafe { *out_match = false };
        return SiftStatus::Ok;
    }
    let mut rmsg = [0u8; 128];
    let (st, c) = unsafe {
        call_op(
            12,
            2,
            |c| {
                c.p[0] = re_ptr;
                c.p[1] = s.cast_mut().cast();
                c.i[1] = i64::from(len);
                c.p[2] = rmsg.as_mut_ptr().cast();
                c.u[0] = rmsg.len() as u64;
            },
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    if c.i[2] == 2 {
        let rstr = unsafe { CStr::from_ptr(rmsg.as_ptr().cast()) }
            .to_str()
            .unwrap_or("regex error");
        let full = format!("regular expression failed: {rstr}");
        return set_err(err, SiftStatus::ErrRegex, &full);
    }
    unsafe { *out_match = c.i[2] == 0 };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_bm25_host_matcher_raw_pfx(
    kind: u32,
    text: *const c_char,
    textlen: c_int,
    re: *mut c_void,
    out_ptr: *mut *const c_char,
    out_owned: *mut *mut c_char,
    out_len: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    const SQ_FUZZY: u32 = 4;
    const SQ_REGEX: u32 = 3;
    unsafe {
        *out_ptr = ptr::null();
        *out_owned = ptr::null_mut();
        *out_len = 0;
    }
    if kind == SQ_FUZZY {
        let n = if textlen > 0 {
            unsafe { call_op_ok(12, 5, |c| c.p[0] = text.cast_mut().cast()) }.i[1] as c_int
        } else {
            0
        };
        unsafe {
            *out_ptr = text;
            *out_len = n;
        }
        return SiftStatus::Ok;
    }
    if kind == SQ_REGEX {
        let (st, c) = unsafe { call_op(12, 1, |c| c.p[0] = re, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        if c.b[0] {
            unsafe {
                *out_owned = c.p[1].cast();
                *out_ptr = c.p[1].cast();
                *out_len = c.i[3] as c_int;
            }
        }
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn sift_bm25_host_is_utf8() -> bool {
    unsafe { call_op_ok(13, 0, |_| {}) }.b[0]
}

#[inline]
pub(crate) unsafe fn sift_bm25_host_analyzer_ts_begin(a: *mut c_void) {
    let _ = unsafe { call_op_ok(13, 1, |c| c.p[0] = a) };
}

#[inline]
pub(crate) unsafe fn sift_bm25_host_ts_begin(ts: *mut c_void) {
    let _ = unsafe { call_op_ok(13, 2, |c| c.p[0] = ts) };
}

#[inline]
pub(crate) unsafe fn sift_bm25_host_ts_open(
    tsconfig: *const c_char,
    mcxt: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe {
        call_op(
            13,
            3,
            |c| {
                c.p[0] = tsconfig.cast_mut().cast();
                c.p[1] = mcxt;
            },
            err,
        )
    };
    unsafe {
        *out = if st == SiftStatus::Ok {
            c.p[2]
        } else {
            ptr::null_mut()
        }
    };
    st
}

#[inline]
pub(crate) unsafe fn sift_bm25_host_check_encoding(
    utf8_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { call_op(13, 4, |_| {}, err) };
    if st == SiftStatus::Ok {
        unsafe { *utf8_out = c.b[0] };
    }
    st
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_bm25_host_options_read(
    opts: *const c_void,
    case_fold: *mut bool,
    accent_fold: *mut bool,
    accent_fold_set: *mut bool,
    prefix_index: *mut c_int,
    analyzer: *mut c_int,
    stemmer: *mut *const c_char,
    fields: *mut *const c_char,
) {
    let c = unsafe { call_op_ok(13, 5, |c| c.p[0] = opts.cast_mut()) };
    unsafe {
        *case_fold = c.b[0];
        *accent_fold = c.b[1];
        *accent_fold_set = c.b[2];
        *prefix_index = c.i[1] as c_int;
        *analyzer = c.i[2] as c_int;
        *stemmer = c.p[1].cast();
        *fields = c.p[2].cast();
    }
}

#[inline]
pub(crate) unsafe fn sift_bm25_host_verify_mbstr_try(
    src: *const c_char,
    len: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            13,
            6,
            |c| {
                c.p[0] = src.cast_mut().cast();
                c.i[1] = i64::from(len);
            },
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn host_call(
    op: i32,
    sub: i64,
    ptrs: &[*mut c_void],
    ints: &[i64],
    uints: &[u64],
    bools: &[bool],
    err: *mut SiftErrBuf,
) -> (SiftStatus, Bm25HostCall) {
    let mut c = Bm25HostCall::zeroed();
    c.i[0] = sub;
    for (idx, &v) in ptrs.iter().enumerate() {
        c.p[idx] = v;
    }
    for (idx, &v) in ints.iter().enumerate() {
        c.i[idx + 1] = v;
    }
    for (idx, &v) in uints.iter().enumerate() {
        c.u[idx] = v;
    }
    for (idx, &v) in bools.iter().enumerate() {
        c.b[idx] = v;
    }
    let st = unsafe { sift_bm25_host_op(op, &raw mut c, err) };
    (st, c)
}

#[inline]
pub(crate) unsafe fn host_call_bool(
    op: i32,
    sub: i64,
    ptrs: &[*mut c_void],
    ints: &[i64],
    uints: &[u64],
    bools: &[bool],
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, res) = unsafe { host_call(op, sub, ptrs, ints, uints, bools, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = res.b[0] };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_bm25_host_text_read_try(
    cb: Option<unsafe extern "C" fn(*mut c_void, c_int, *mut u8, c_int)>,
    arg: *mut c_void,
    offset: c_int,
    dst: *mut u8,
    len: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let Some(f) = cb else {
        return SiftStatus::Ok;
    };
    unsafe { host_try_void(err, || f(arg, offset, dst, len)) }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_bm25_host_term_emit_try(
    cb: Option<unsafe extern "C" fn(*mut c_void, *const c_char, c_int, u32, bool)>,
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    pos: u32,
    positioned: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let Some(f) = cb else {
        return SiftStatus::Ok;
    };
    unsafe { host_try_void(err, || f(arg, term, len, pos, positioned)) }
}

#[inline]
pub(crate) unsafe fn sift_bm25_host_fst_block_cb_try(
    cb: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    arg: *mut c_void,
    blk: u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let Some(f) = cb else {
        unsafe { *out = false };
        return SiftStatus::Ok;
    };
    unsafe { host_try_out(out, err, || f(arg, blk)) }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_bm25_host_dict_skip_try(
    cb: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const c_char,
            c_int,
            *mut *const c_char,
            *mut c_int,
        ) -> bool,
    >,
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    next: *mut *const c_char,
    nextlen: *mut c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let Some(f) = cb else {
        unsafe { *out = false };
        return SiftStatus::Ok;
    };
    unsafe { host_try_out(out, err, || f(arg, term, len, next, nextlen)) }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_bm25_host_dict_sample_try(
    cb: Option<unsafe extern "C" fn(*mut c_void, *const c_char, c_int, u64, u64)>,
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    post: u64,
    cnt: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let Some(f) = cb else {
        return SiftStatus::Ok;
    };
    unsafe { host_try_void(err, || f(arg, term, len, post, cnt)) }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_bm25_host_dict_visit_try(
    cb: Option<
        unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *const SiftTermInfo) -> bool,
    >,
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    info: *const SiftTermInfo,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let Some(f) = cb else {
        unsafe { *out = false };
        return SiftStatus::Ok;
    };
    unsafe { host_try_out(out, err, || f(arg, term, len, info)) }
}
