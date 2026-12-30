use sift_abi::handles::{ConditionVariable, SiftAtomicBound};
pub mod eval;
pub mod io;
pub mod live;
pub mod par;
pub mod seg;
pub mod stats;
use crate::SiftTermInfo;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_TERM_BYTES;
use sift_pg_base::pg_leaf;
unsafe extern "C" {
    #[link_name = "sift_bm25_host_try"]
    pub(crate) fn pg_try(
        cb: unsafe extern "C" fn(*mut c_void),
        ctx: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "sift_bm25_host_check_interrupts"]
    pub fn pg_check_interrupts(err: *mut SiftErrBuf) -> SiftStatus;
    #[link_name = "sift_bm25_raise_err"]
    pub fn pg_raise_err(st: SiftStatus, err: *const SiftErrBuf) -> !;
    pub fn bm25_raise(st: SiftStatus, err: *const SiftErrBuf) -> !;
    pub fn sift_codec_corrupt(what: *const c_char) -> !;
    pub fn rs_register_drop(
        mcxt: *mut HostMemCtx,
        ptr: *mut c_void,
        drop_fn: unsafe extern "C" fn(*mut c_void),
    );
    pub fn rs_register_drop_handle(
        mcxt: *mut HostMemCtx,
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
    unsafe {
        struct TryValCtx<F, T> {
            f: F,
            out: Option<T>,
        }
        unsafe extern "C" fn tramp<F: FnMut() -> T, T>(p: *mut c_void) {
            let c = unsafe { &mut *(p.cast::<TryValCtx<F, T>>()) };
            c.out = Some((c.f)());
        }
        let mut ctx = TryValCtx { f, out: None };
        let st = pg_try(tramp::<F, T>, (&raw mut ctx).cast(), err);
        if st == SiftStatus::Ok {
            (st, ctx.out)
        } else {
            (st, None)
        }
    }
}
#[inline]
pub(crate) unsafe fn host_try<T, F: FnMut() -> T>(f: F) -> Result<T, sift_host::SiftError> {
    let mut out: Option<T> = None;
    sift_pg_base::guard::call_host(|eb| {
        let (st, val) = unsafe { host_try_val(eb, f) };
        out = val;
        st
    })?;
    out.ok_or_else(|| sift_host::SiftError::invariant("host_try completed without output"))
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
    unsafe {
        let (st, val) = host_try_val(err, f);
        if let Some(v) = val {
            *out = v;
        }
        st
    }
}
macro_rules! bm25_dual_try {
    ($(
        void $name:ident($($arg:ident: $ty:ty),* $(,)?) => pg: $pg:expr; embed: $emb:expr;
    )*) => {$(
        #[inline]
        #[allow(clippy::too_many_arguments)]
        pub(crate) unsafe fn $name($($arg: $ty),*) -> Result<(), sift_host::SiftError> {
            unsafe {
                $crate::dispatch::host_try(|| {
                    #[cfg(feature = "host-pg")]
                    { $pg; }
                    #[cfg(not(feature = "host-pg"))]
                    { $emb; }
                })
            }
        }
    )*};
    ($(
        out $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $out_ty:ty => pg: $pg:expr; embed: $emb:expr;
    )*) => {$(
        #[inline]
        #[allow(clippy::too_many_arguments)]
        pub(crate) unsafe fn $name($($arg: $ty),*) -> Result<$out_ty, sift_host::SiftError> {
            unsafe {
                $crate::dispatch::host_try(|| {
                    #[cfg(feature = "host-pg")]
                    { $pg }
                    #[cfg(not(feature = "host-pg"))]
                    { $emb }
                })
            }
        }
    )*};
}
pub(crate) use bm25_dual_try;
macro_rules! bm25_try_fns {
    ($(
        void $name:ident($($arg:ident: $ty:ty),* $(,)?) => $body:expr;
    )*) => {$(
        #[inline]
        #[allow(clippy::too_many_arguments)]
        pub(crate) unsafe fn $name($($arg: $ty,)* err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus {
            unsafe { $crate::dispatch::host_try_void(err, || { $body; }) }
        }
    )*};
    ($(
        out $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $out_ty:ty => $body:expr;
    )*) => {$(
        #[inline]
        #[allow(clippy::too_many_arguments)]
        pub(crate) unsafe fn $name($($arg: $ty,)* out: *mut $out_ty, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus {
            unsafe { $crate::dispatch::host_try_out(out, err, || $body) }
        }
    )*};
}
pub(crate) use bm25_try_fns;
#[cfg(not(feature = "host-pg"))]
sift_pg_base::pg_leaf!(ContextReset, sift_host_context_reset, call(err: *mut SiftErrBuf) -> SiftStatus, in cx: *mut HostMemCtx);
#[cfg(not(feature = "host-pg"))]
sift_pg_base::pg_leaf!(ContextDelete, sift_host_context_delete, call(err: *mut SiftErrBuf) -> SiftStatus, in cx: *mut HostMemCtx);
#[cfg(not(feature = "host-pg"))]
sift_pg_base::pg_leaf!(ChunkContext, sift_host_chunk_context, call(err: *mut SiftErrBuf) -> SiftStatus, in ptr: *mut c_void, out context: *mut HostMemCtx);
#[cfg(all(feature = "testing", not(feature = "host-pg")))]
sift_pg_base::pg_leaf!(ContextAllocated, sift_host_context_allocated, call(err: *mut SiftErrBuf) -> SiftStatus, in cx: *mut HostMemCtx, out bytes: usize);
#[cfg(not(feature = "host-pg"))]
sift_pg_base::pg_leaf!(ChunkSpace, sift_host_chunk_space, call(err: *mut SiftErrBuf) -> SiftStatus, in ptr: *mut c_void, out bytes: usize);
#[cfg(not(feature = "host-pg"))]
sift_pg_base::pg_leaf!(Bm25Free, sift_bm25_pg_free, call(err: *mut SiftErrBuf) -> SiftStatus, in p0: *mut c_void);
sift_pg_base::pg_leaf!(Bm25Budget, sift_bm25_pg_budget, call(err: *mut SiftErrBuf) -> SiftStatus, in u0: u64, in p0: *mut HostMemCtx, in u2: u64, in u1: u64);
#[cfg(not(feature = "host-pg"))]
sift_pg_base::pg_leaf!(
    StackCheck,
    sift_host_stack_check,
    call(err: *mut SiftErrBuf) -> SiftStatus,
);
sift_pg_base::pg_leaf!(
    MemorySample,
    sift_host_memory_sample,
    call(err: *mut SiftErrBuf) -> SiftStatus,
);
#[cfg(not(feature = "host-pg"))]
sift_pg_base::pg_leaf!(Bm25Text, sift_bm25_pg_text, call(err: *mut SiftErrBuf) -> SiftStatus, out p1: *mut core::ffi::c_char, in p0: *mut c_void, out i0: i64);
sift_pg_base::pg_leaf!(Bm25Float, sift_bm25_pg_float, call(err: *mut SiftErrBuf) -> SiftStatus, in f0: f64, in p0: *mut core::ffi::c_char);
sift_pg_base::pg_leaf!(Bm25Regex, sift_bm25_pg_regex, call(err: *mut SiftErrBuf) -> SiftStatus, in i0: i64, out i1: i64, in p0: *mut c_void, out p1: *mut c_void, out i2: i64, out b1: bool, in p2: *mut core::ffi::c_char, in u0: u64, out b0: bool, out i3: i64);
sift_pg_base::pg_leaf!(Bm25Encoding, sift_bm25_pg_encoding, call(err: *mut SiftErrBuf) -> SiftStatus, in i0: i64, out b0: bool, in p0: *mut c_void, out p2: *mut c_void, out p1: *mut c_void, out i1: i64, out i2: i64, out b1: bool, out b2: bool);
sift_pg_base::pg_leaf!(Bm25Lz4, sift_bm25_pg_lz4, call(err: *mut SiftErrBuf) -> SiftStatus, in i0: i64, out b0: bool, out i1: i64, out i3: i64, in p0: *mut c_void, in p1: *mut c_void, in i2: i64);
sift_pg_base::pg_leaf!(Bm25Spool, sift_bm25_pg_spool, call(err: *mut SiftErrBuf) -> SiftStatus, in i0: i64, in p0: *mut sift_pg_base::abi::engine::CStreamWriter, out p1: *mut sift_pg_base::abi::engine::CStreamWriter, in u0: u64, in p2: *mut c_void, out u1: u64);
sift_pg_base::pg_leaf!(Bm25Limits, sift_bm25_pg_limits, call(err: *mut SiftErrBuf) -> SiftStatus, in i0: i64, out i1: i64, out i2: i64, out i3: i64, out i4: i64, out i5: i64, out i6: i64, out u0: u64, out b0: bool, out u1: u64, out u2: u64, out u3: u64, out u4: u64, out u5: u64);
sift_pg_base::pg_leaf!(Bm25Corrupt, sift_bm25_pg_corrupt, call(err: *mut SiftErrBuf) -> SiftStatus, in i0: i64, in p0: *mut sift_abi::HostRel, in u0: u64, in p1: *mut core::ffi::c_char, in u1: u64, in u2: u64, in u3: u64, in u4: u64, in f0: f64);
sift_pg_base::pg_leaf!(Bm25Cache, sift_bm25_pg_cache, call(err: *mut SiftErrBuf) -> SiftStatus, in i0: i64, out p1: *mut sift_abi::ffi::CRelFileLocator, in p0: *mut c_void, out u0: u64, out u1: u64, out b0: bool, in i1: i64, in p2: *mut c_void, in p3: *mut c_void, in p4: *mut c_void);
sift_pg_base::pg_leaf!(Bm25Directory, sift_bm25_pg_directory, call(err: *mut SiftErrBuf) -> SiftStatus, in i0: i64, in p0: *mut c_void, out p1: *mut c_void, out i1: i64, out u0: u64, out u1: u64, out f0: f64, out f1: f64, in i2: i64);
sift_pg_base::pg_leaf!(Bm25Query, sift_bm25_pg_query, call(err: *mut SiftErrBuf) -> SiftStatus, in i0: i64, out i1: i64, in p2: *mut c_void, out p0: *mut c_void, out p1: *mut c_void, out b0: bool);
sift_pg_base::pg_leaf!(Bm25Parallel, sift_bm25_pg_parallel, call(err: *mut SiftErrBuf) -> SiftStatus, in i0: i64, out p0: *mut c_void, out p1: *mut SiftAtomicBound, out p2: *mut c_void, out p3: *mut ConditionVariable, out p4: *mut u8, out p5: *mut ConditionVariable, out p6: *mut c_void, out p7: *mut ConditionVariable, out u0: u64, out u1: u64, out u2: u64, out u3: u64, out u4: u64, out u5: u64, in i1: i64, out f0: f64);
#[cfg(feature = "host-pg")]
pub(crate) use sift_pg_base::pg::PgMcxtGuard;
#[cfg(feature = "host-pg")]
pub(crate) use sift_pg_base::pg::mcxt::mcxt_current as pg_mcxt_current;
#[cfg(not(feature = "host-pg"))]
unsafe extern "C" {
    #[link_name = "sift_bm25_mcxt_current"]
    pub(crate) fn pg_mcxt_current() -> *mut HostMemCtx;
    #[link_name = "sift_bm25_mcxt_switch"]
    fn sift_bm25_switch_cx(cx: *mut HostMemCtx) -> *mut HostMemCtx;
}
#[cfg(not(feature = "host-pg"))]
#[derive(Debug)]
pub(crate) struct Bm25EmbedMcxtGuard {
    prev: *mut HostMemCtx,
}
#[cfg(not(feature = "host-pg"))]
pub(crate) use Bm25EmbedMcxtGuard as PgMcxtGuard;
#[cfg(not(feature = "host-pg"))]
impl Bm25EmbedMcxtGuard {
    #[inline]
    pub(crate) unsafe fn switch(cx: *mut HostMemCtx) -> Self {
        let prev = unsafe { sift_bm25_switch_cx(cx) };
        Self { prev }
    }
}
#[cfg(not(feature = "host-pg"))]
impl Drop for Bm25EmbedMcxtGuard {
    #[inline]
    fn drop(&mut self) {
        if !self.prev.is_null() {
            unsafe {
                let _ = sift_bm25_switch_cx(self.prev);
            }
        }
    }
}
unsafe extern "C" {
    #[link_name = "sift_bm25_mcxt_create"]
    pub(crate) fn pg_mcxt_create(
        cx: *mut HostMemCtx,
        name: *const c_char,
        small: bool,
        out: *mut *mut HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "sift_bm25_alloc"]
    pub(crate) fn pg_alloc(
        cx: *mut HostMemCtx,
        bytes: usize,
        zero: bool,
        huge: bool,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "sift_bm25_alloc_aligned"]
    pub(crate) fn pg_alloc_aligned(
        cx: *mut HostMemCtx,
        bytes: usize,
        align: usize,
        zero: bool,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
sift_pg_base::pg_extern! {
    pub(crate) fn sift_bm25_repalloc(ptr: *mut u8, bytes: usize, huge: bool, out: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
}
#[inline]
pub(crate) unsafe fn pg_mcxt_reset(cx: *mut HostMemCtx) {
    #[cfg(feature = "host-pg")]
    // SAFETY: `cx` is a live `MemoryContext` or null.
    unsafe {
        sift_pg_base::pg::mcxt::mcxt_reset(cx)
    };
    #[cfg(not(feature = "host-pg"))]
    let _ = unsafe { ContextReset { cx }.run() };
}
#[inline]
pub(crate) unsafe fn pg_mcxt_delete(cx: *mut HostMemCtx) {
    #[cfg(feature = "host-pg")]
    // SAFETY: `cx` is a live `MemoryContext` or null.
    unsafe {
        sift_pg_base::pg::mcxt::mcxt_delete(cx)
    };
    #[cfg(not(feature = "host-pg"))]
    let _ = unsafe { ContextDelete { cx }.run() };
}
#[inline]
pub(crate) unsafe fn pg_chunk_mcxt(ptr: *mut u8) -> *mut HostMemCtx {
    #[cfg(feature = "host-pg")]
    // SAFETY: `ptr` is a palloc'd chunk.
    unsafe {
        sift_pg_base::pg::externs::sift_r3_host_mcxt_chunk_ctx(ptr)
    }
    #[cfg(not(feature = "host-pg"))]
    unsafe {
        ChunkContext {
            ptr: ptr.cast(),
            ..Default::default()
        }
        .run()
        .context
    }
}
#[cfg(feature = "testing")]
#[inline]
pub(crate) unsafe fn pg_mcxt_allocated(cx: *mut HostMemCtx) -> usize {
    #[cfg(feature = "host-pg")]
    // SAFETY: `cx` is a live `MemoryContext` or null.
    unsafe {
        sift_pg_base::pg::mcxt::mcxt_allocated(cx, true)
    }
    #[cfg(not(feature = "host-pg"))]
    unsafe {
        ContextAllocated {
            cx,
            ..Default::default()
        }
        .run()
        .bytes
    }
}
#[inline]
pub(crate) unsafe fn pg_mem_chunk_space(ptr: *mut u8) -> usize {
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    // SAFETY: `ptr` is a palloc'd chunk.
    unsafe {
        sift_pg_base::pg::server::GetMemoryChunkSpace(ptr.cast())
    }
    #[cfg(all(feature = "host-pg", not(feature = "testing")))]
    {
        let _ = ptr;
        0
    }
    #[cfg(not(feature = "host-pg"))]
    unsafe {
        ChunkSpace {
            ptr: ptr.cast(),
            ..Default::default()
        }
        .run()
        .bytes
    }
}
#[inline]
pub(crate) unsafe fn pg_pfree<T>(ptr: *mut T) {
    if !ptr.is_null() {
        #[cfg(feature = "host-pg")]
        // SAFETY: `ptr` is a non-null palloc'd pointer.
        unsafe {
            sift_pg_base::pg::externs::pfree(ptr.cast())
        };
        #[cfg(not(feature = "host-pg"))]
        let _ = unsafe { crate::dispatch::Bm25Free { p0: ptr.cast() }.run() };
    }
}
#[inline]
pub(crate) unsafe fn pg_check_stack(err: *mut SiftErrBuf) -> SiftStatus {
    #[cfg(feature = "host-pg")]
    // SAFETY: Runs `check_stack_depth()` inside a single PG_TRY frame.
    unsafe {
        crate::index_access::guarded_status(err, || sift_pg_base::pg::externs::check_stack_depth())
    }
    #[cfg(not(feature = "host-pg"))]
    unsafe {
        crate::dispatch::StackCheck {}.call(err)
    }
}
#[inline]
pub(crate) fn pg_mem_sample() {
    let _ = unsafe { crate::dispatch::MemorySample {}.run() };
}
/* ---- Text, float, regex, encoding, TS, options, callback wrappers (op 10..14) ---- */
#[inline]
pub(crate) unsafe fn pos_text_slice(
    doc: *const sift_abi::handles::Varlena,
    ptr_out: *mut *const c_char,
    len_out: *mut c_int,
) {
    #[cfg(feature = "host-pg")]
    // SAFETY: `doc` is a live unpacked `text *`; `ptr_out` and `len_out` are valid out-pointers.
    unsafe {
        let (p, n) = crate::index_access::host::system::varlena_slice(doc.cast());
        *ptr_out = p.cast();
        *len_out = n as c_int;
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let c = unsafe { pg_leaf!(crate::dispatch::Bm25Text; p0: doc.cast_mut()).run() };
        unsafe {
            *ptr_out = c.p1.cast();
            *len_out = c.i0 as i32;
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_bm25_host_float_shortest(f: f32, buf: *mut c_char) {
    let _ = unsafe {
        crate::dispatch::Bm25Float {
            f0: f64::from(f),
            p0: buf.cast(),
        }
        .run()
    };
}
unsafe fn compile_one_regex(
    pat: &[u8],
    loc: c_int,
) -> Result<(*mut c_void, bool), sift_host::SiftError> {
    let mut rmsg = [0u8; 128];
    let c = unsafe {
        pg_leaf!(crate::dispatch::Bm25Regex; i0: 0, p0: pat.as_ptr().cast_mut(), i1: pat.len() as i64, p2: rmsg.as_mut_ptr(), u0: rmsg.len() as u64)
        .try_run()?
    };
    if c.i2 != 0 {
        let rstr = unsafe { CStr::from_ptr(rmsg.as_ptr().cast()) }
            .to_str()
            .unwrap_or("invalid regex");
        return Err(sift_host::SiftError::syntax(format!(
            "sift query: invalid regular expression: {rstr} at position {loc}"
        )));
    }
    Ok((c.p1, c.b1))
}
pub(crate) unsafe fn sift_bm25_host_regex_compile(
    pat: *const c_char,
    len: c_int,
    loc: c_int,
) -> Result<(*mut c_void, bool), sift_host::SiftError> {
    let slice = unsafe { crate::guard::opt_slice(pat.cast::<u8>(), len.max(0) as usize) };
    let (raw_re, backref) = unsafe { compile_one_regex(slice, loc)? };
    let _ = unsafe { pg_leaf!(crate::dispatch::Bm25Regex; i0: 3, p0: raw_re).run() };
    if backref {
        return Err(sift_host::SiftError::syntax(format!(
            "sift query: back-references are not supported in a regular expression at position {loc}"
        )));
    }
    let mut opt = 0usize;
    if slice.len() >= 2 && slice[0] == b'(' && slice[1] == b'?' {
        let k = slice[2..]
            .iter()
            .position(|b| !b"cimnpstw".contains(b))
            .map_or(slice.len(), |p| p + 2);
        if k < slice.len() && slice[k] == b')' {
            opt = k + 1;
        }
    }
    let mut anchored = Vec::with_capacity(slice.len() + 7);
    anchored.extend_from_slice(&slice[..opt]);
    anchored.extend_from_slice(b"^(?:");
    anchored.extend_from_slice(&slice[opt..]);
    anchored.extend_from_slice(b")$");
    let (re, _) = unsafe { compile_one_regex(&anchored, loc)? };
    let pc = match unsafe { pg_leaf!(crate::dispatch::Bm25Regex; i0: 1, p0: re).try_run() } {
        Ok(pc) => pc,
        Err(e) => {
            let _ = unsafe { pg_leaf!(crate::dispatch::Bm25Regex; i0: 3, p0: re).run() };
            return Err(e);
        }
    };
    if pc.b0 {
        unsafe { pg_pfree(pc.p1) };
        if (pc.i2 as usize) > SIFT_MAX_TERM_BYTES {
            let _ = unsafe { pg_leaf!(crate::dispatch::Bm25Regex; i0: 3, p0: re).run() };
            return Ok((ptr::null_mut(), true));
        }
    }
    if let Err(e) = unsafe { pg_leaf!(crate::dispatch::Bm25Regex; i0: 4, p0: re).try_run() } {
        let _ = unsafe { pg_leaf!(crate::dispatch::Bm25Regex; i0: 3, p0: re).run() };
        return Err(e);
    }
    Ok((re, false))
}
pub(crate) unsafe fn sift_bm25_host_regex_exec(
    re_ptr: *mut c_void,
    s: *const c_char,
    len: c_int,
) -> Result<bool, sift_host::SiftError> {
    if re_ptr.is_null() {
        return Ok(false);
    }
    let mut rmsg = [0u8; 128];
    let c = unsafe {
        pg_leaf!(crate::dispatch::Bm25Regex; i0: 2, p0: re_ptr, p1: s.cast_mut(), i1: i64::from(len), p2: rmsg.as_mut_ptr(), u0: rmsg.len() as u64)
        .try_run()?
    };
    if c.i2 == 2 {
        let rstr = unsafe { CStr::from_ptr(rmsg.as_ptr().cast()) }
            .to_str()
            .unwrap_or("regex error");
        return Err(sift_host::SiftError::new(sift_host::SiftErrorKind::Regex {
            msg: format!("regular expression failed: {rstr}"),
        }));
    }
    Ok(c.i2 == 0)
}
pub(crate) unsafe fn sift_bm25_host_matcher_raw_pfx(
    kind: u32,
    text: *const c_char,
    textlen: c_int,
    re: *mut c_void,
) -> Result<(*const c_char, *mut c_char, c_int), sift_host::SiftError> {
    use sift_pg_base::abi::consts_shared::{SQ_FUZZY, SQ_REGEX};

    if kind == SQ_FUZZY {
        let n = if textlen > 0 {
            unsafe { pg_leaf!(crate::dispatch::Bm25Regex; i0: 5, p0: text.cast_mut()).run() }.i1
                as i32
        } else {
            0
        };
        return Ok((text, ptr::null_mut(), n));
    }
    if kind == SQ_REGEX {
        let c = unsafe { pg_leaf!(crate::dispatch::Bm25Regex; i0: 1, p0: re).try_run()? };
        if c.b0 {
            return Ok((c.p1.cast(), c.p1.cast(), c.i3 as i32));
        }
    }
    Ok((ptr::null(), ptr::null_mut(), 0))
}
#[inline]
pub(crate) fn sift_bm25_host_is_utf8() -> bool {
    unsafe { pg_leaf!(crate::dispatch::Bm25Encoding; i0: 0).run() }.b0
}
#[inline]
pub(crate) unsafe fn sift_bm25_host_analyzer_ts_begin(a: *mut c_void) {
    let _ = unsafe { pg_leaf!(crate::dispatch::Bm25Encoding; i0: 1, p0: a).run() };
}
#[inline]
pub(crate) unsafe fn sift_bm25_host_ts_begin(ts: *mut c_void) {
    let _ = unsafe { pg_leaf!(crate::dispatch::Bm25Encoding; i0: 2, p0: ts).run() };
}
#[inline]
pub(crate) unsafe fn sift_bm25_host_ts_open(
    tsconfig: *const c_char,
    mcxt: *mut HostMemCtx,
) -> Result<*mut c_void, sift_host::SiftError> {
    let c = unsafe {
        pg_leaf!(crate::dispatch::Bm25Encoding; i0: 3, p0: tsconfig.cast_mut(), p1: mcxt)
            .try_run()?
    };
    Ok(c.p2)
}
#[inline]
pub(crate) fn sift_bm25_host_check_encoding() -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg_leaf!(crate::dispatch::Bm25Encoding; i0: 4).try_run()? };
    Ok(c.b0)
}
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_bm25_host_options_read(
    opts: *const c_void,
    case_fold: &mut bool,
    accent_fold: &mut bool,
    accent_fold_set: &mut bool,
    prefix_index: &mut c_int,
    analyzer: &mut c_int,
    stemmer: &mut *const c_char,
    fields: &mut *const c_char,
) {
    let c = unsafe { pg_leaf!(crate::dispatch::Bm25Encoding; i0: 5, p0: opts.cast_mut()).run() };
    *case_fold = c.b0;
    *accent_fold = c.b1;
    *accent_fold_set = c.b2;
    *prefix_index = c.i1 as i32;
    *analyzer = c.i2 as i32;
    *stemmer = c.p1.cast();
    *fields = c.p2.cast();
}
#[inline]
pub(crate) unsafe fn sift_bm25_host_verify_mbstr_try(
    src: *const c_char,
    len: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg_leaf!(crate::dispatch::Bm25Encoding; i0: 6, p0: src.cast_mut(), i1: i64::from(len))
            .try_call()
    }
}
#[inline]
pub(crate) unsafe fn sift_bm25_host_text_read_try(
    cb: Option<unsafe extern "C" fn(*mut c_void, c_int, *mut u8, c_int)>,
    arg: *mut c_void,
    offset: c_int,
    dst: *mut u8,
    len: c_int,
) -> Result<(), sift_host::SiftError> {
    match cb {
        Some(f) => unsafe { host_try(|| f(arg, offset, dst, len)) },
        None => Ok(()),
    }
}
#[inline]
pub(crate) unsafe fn sift_bm25_host_term_emit_try(
    cb: Option<unsafe extern "C" fn(*mut c_void, *const c_char, c_int, u32, bool)>,
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    pos: u32,
    positioned: bool,
) -> Result<(), sift_host::SiftError> {
    match cb {
        Some(f) => unsafe { host_try(|| f(arg, term, len, pos, positioned)) },
        None => Ok(()),
    }
}
#[inline]
pub(crate) unsafe fn sift_bm25_host_fst_block_cb_try(
    cb: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    arg: *mut c_void,
    blk: u64,
) -> Result<bool, sift_host::SiftError> {
    match cb {
        Some(f) => unsafe { host_try(|| f(arg, blk)) },
        None => Ok(false),
    }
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
) -> Result<bool, sift_host::SiftError> {
    match cb {
        Some(f) => unsafe { host_try(|| f(arg, term, len, next, nextlen)) },
        None => Ok(false),
    }
}
#[inline]
pub(crate) unsafe fn sift_bm25_host_dict_sample_try(
    cb: Option<unsafe extern "C" fn(*mut c_void, *const c_char, c_int, u64, u64)>,
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    post: u64,
    cnt: u64,
) -> Result<(), sift_host::SiftError> {
    match cb {
        Some(f) => unsafe { host_try(|| f(arg, term, len, post, cnt)) },
        None => Ok(()),
    }
}
#[inline]
pub(crate) unsafe fn sift_bm25_host_dict_visit_try(
    cb: Option<
        unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *const SiftTermInfo) -> bool,
    >,
    arg: *mut c_void,
    term: *const c_char,
    len: c_int,
    info: *const SiftTermInfo,
) -> Result<bool, sift_host::SiftError> {
    match cb {
        Some(f) => unsafe { host_try(|| f(arg, term, len, info)) },
        None => Ok(false),
    }
}
