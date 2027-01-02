pub mod eval;
pub mod io;
pub mod live;
pub mod seg;
pub mod stats;
#[cfg(not(feature = "host-pg"))]
use crate::host::unwrap_or_raise;
use core::ffi::{CStr, c_char, c_int, c_void};
use sift_abi::HostRegex;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_TERM_BYTES;
use sift_pg_base::pg_leaf;
unsafe extern "C" {
    #[link_name = "sift_bm25_host_try"]
    pub(crate) fn pg_try(cb: unsafe extern "C" fn(*mut c_void), ctx: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    #[link_name = "sift_bm25_host_check_interrupts"]
    pub fn pg_check_interrupts(err: *mut SiftErrBuf) -> SiftStatus;
    #[link_name = "sift_bm25_raise_err"]
    pub fn pg_raise_err(st: SiftStatus, err: *const SiftErrBuf) -> !;
    pub fn bm25_raise(st: SiftStatus, err: *const SiftErrBuf) -> !;
    pub fn sift_codec_corrupt(what: *const c_char) -> !;
    pub fn rs_register_drop(mcxt: *mut HostMemCtx, ptr: *mut c_void, drop_fn: unsafe extern "C" fn(*mut c_void));
    pub fn rs_register_drop_handle(
        mcxt: *mut HostMemCtx,
        ptr: *mut c_void,
        drop_fn: unsafe extern "C" fn(*mut c_void),
    ) -> *mut c_void;
    pub fn rs_drop_handle_now(handle: *mut c_void);
}
crate::pg_safe_fns! {
#[inline]
pub fn host_try<T, F: FnOnce() -> T>(f: F) -> Result<T, sift_host::SiftError> { sift_pg_base::guard::try_result(pg_try, f) }
}
macro_rules! bm25_dual_try {
    ($(
        safe $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $out_ty:ty => pg: $pg:expr; embed: $emb:expr;
    )*) => {$(
        #[inline]
        #[allow(clippy::too_many_arguments)]
        pub(crate) fn $name($($arg: $ty),*) -> Result<$out_ty, sift_host::SiftError> {
            // SAFETY: the arguments are live borrows, and each body keeps within the lengths it is given.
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
macro_rules! bm25_leaf_run {
    ($($op:ident)::+; $($field:ident : $val:expr),* $(,)?) => {
        unsafe { $crate::host::unwrap_or_raise(sift_pg_base::pg_leaf!($($op)::+; $($field: $val),*).try_run()) }
    };
}
macro_rules! bm25_leaf_try {
    ($($op:ident)::+; $($field:ident : $val:expr),* $(,)?) => {
        unsafe { sift_pg_base::pg_leaf!($($op)::+; $($field: $val),*).try_call() }
    };
}
macro_rules! bm25_leaf_try_run {
    ($($op:ident)::+; $($field:ident : $val:expr),* $(,)?) => {
        unsafe { sift_pg_base::pg_leaf!($($op)::+; $($field: $val),*).try_run() }
    };
}
pub(crate) use bm25_leaf_run;
pub(crate) use bm25_leaf_try;
pub(crate) use bm25_leaf_try_run;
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
pub(crate) use sift_pg_base::c::sift_host_free as pg_pfree;
sift_pg_base::pg_leaf!(Bm25Budget, sift_bm25_pg_budget, call(err: *mut SiftErrBuf) -> SiftStatus, in u0: u64, in p0: *mut HostMemCtx, in u2: u64, in u1: u64);
#[cfg(not(feature = "host-pg"))]
sift_pg_base::pg_leaf!(StackCheck, sift_host_stack_check, call(err: *mut SiftErrBuf) -> SiftStatus,);
sift_pg_base::pg_leaf!(MemorySample, sift_host_memory_sample, call(err: *mut SiftErrBuf) -> SiftStatus,);
#[cfg(not(feature = "host-pg"))]
sift_pg_base::pg_leaf!(Bm25Text, sift_bm25_pg_text, call(err: *mut SiftErrBuf) -> SiftStatus, out p1: *mut core::ffi::c_char, in p0: *mut c_void, out i0: i64);
sift_pg_base::pg_leaf!(Bm25Float, sift_bm25_pg_float, call(err: *mut SiftErrBuf) -> SiftStatus, in f0: f64, in p0: *mut core::ffi::c_char);
sift_pg_base::pg_leaf!(Bm25Regex, sift_bm25_pg_regex, call(err: *mut SiftErrBuf) -> SiftStatus, in i0: i64, out i1: i64, in p0: *mut c_void, out p1: *mut c_void, out i2: i64, out b1: bool, in p2: *mut core::ffi::c_char, in u0: u64, out b0: bool, out i3: i64);
sift_pg_base::pg_leaf!(Bm25Encoding, sift_bm25_pg_encoding, call(err: *mut SiftErrBuf) -> SiftStatus, in i0: i64, out b0: bool, in p0: *mut c_void, out p2: *mut c_void, out p1: *mut c_void, out i1: i64, out i2: i64, out b1: bool, out b2: bool);
sift_pg_base::pg_leaf!(Bm25Lz4, sift_bm25_pg_lz4, call(err: *mut SiftErrBuf) -> SiftStatus, in i0: i64, out b0: bool, out i1: i64, out i3: i64, in p0: *mut c_void, in p1: *mut c_void, in i2: i64);
sift_pg_base::pg_leaf!(Bm25Spool, sift_bm25_pg_spool, call(err: *mut SiftErrBuf) -> SiftStatus, in i0: i64, in p0: *mut sift_pg_base::abi::engine::CStreamWriter, out p1: *mut sift_pg_base::abi::engine::CStreamWriter, in u0: u64, in p2: *mut c_void, out u1: u64);
sift_pg_base::pg_leaf!(Bm25Limits, sift_bm25_pg_limits, call(err: *mut SiftErrBuf) -> SiftStatus, in i0: i64, out i1: i64, out i2: i64, out i3: i64, out i4: i64, out i5: i64, out i6: i64, out u0: u64, out b0: bool, out u1: u64, out u2: u64, out u3: u64, out u4: u64, out u5: u64);
sift_pg_base::pg_leaf!(Bm25Corrupt, sift_bm25_pg_corrupt, call(err: *mut SiftErrBuf) -> SiftStatus, in i0: i64, in p0: *mut sift_abi::HostRel, in u0: u64, in p1: *mut core::ffi::c_char, in u1: u64, in u2: u64, in u3: u64, in u4: u64, in f0: f64);
sift_pg_base::pg_leaf!(Bm25Cache, sift_bm25_pg_cache, call(err: *mut SiftErrBuf) -> SiftStatus, out p1: *mut sift_abi::ffi::CRelFileLocator, in p0: *mut c_void, out u0: u64, out u1: u64, out b0: bool);
sift_pg_base::pg_leaf!(Bm25Directory, sift_bm25_pg_directory, call(err: *mut SiftErrBuf) -> SiftStatus, in i0: i64, in p0: *mut c_void, out p1: *mut c_void, out i1: i64, out u0: u64, out u1: u64, out f0: f64, out f1: f64);
sift_pg_base::pg_leaf!(Bm25Query, sift_bm25_pg_query, call(err: *mut SiftErrBuf) -> SiftStatus, in i0: i64, out i1: i64, in p2: *mut c_void, out p0: *mut c_void, out p1: *mut c_void, out b0: bool);
crate::pg_safe_fns! {
#[cfg(feature = "host-pg")]
pub(crate) fn switch_context(cx: Option<&HostMemCtx>) -> sift_pg_base::pg::PgMcxtGuard { sift_pg_base::pg::PgMcxtGuard::switch(crate::host::context_ptr(cx)) }
}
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
    prev: Option<core::ptr::NonNull<HostMemCtx>>,
}
#[cfg(not(feature = "host-pg"))]
pub(crate) fn switch_context(cx: Option<&HostMemCtx>) -> Bm25EmbedMcxtGuard {
    let prev = unsafe { sift_bm25_switch_cx(crate::host::context_ptr(cx)) };
    Bm25EmbedMcxtGuard { prev: core::ptr::NonNull::new(prev) }
}
#[cfg(not(feature = "host-pg"))]
impl Drop for Bm25EmbedMcxtGuard {
    fn drop(&mut self) {
        if let Some(prev) = self.prev {
            unsafe { sift_bm25_switch_cx(prev.as_ptr()) };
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
pub(crate) fn pg_mcxt_reset(cx: Option<&HostMemCtx>) {
    let Some(cx) = cx else { return };
    let cx = cx.as_ptr();
    unsafe {
        #[cfg(feature = "host-pg")]
        sift_pg_base::pg::mcxt::mcxt_reset(cx);
        #[cfg(not(feature = "host-pg"))]
        unwrap_or_raise(ContextReset { cx }.try_call());
    }
}
#[inline]
pub(crate) fn pg_mcxt_delete(cx: Option<&HostMemCtx>) {
    let Some(cx) = cx else { return };
    let cx = cx.as_ptr();
    unsafe {
        #[cfg(feature = "host-pg")]
        sift_pg_base::pg::mcxt::mcxt_delete(cx);
        #[cfg(not(feature = "host-pg"))]
        unwrap_or_raise(ContextDelete { cx }.try_call());
    }
}
#[inline]
pub(crate) fn pg_chunk_mcxt<T>(value: &T) -> Option<&HostMemCtx> {
    let ptr = core::ptr::from_ref(value).cast_mut().cast::<u8>();
    unsafe {
        #[cfg(feature = "host-pg")]
        {
            sift_pg_base::pg::externs::sift_r3_host_mcxt_chunk_ctx(ptr).as_ref()
        }
        #[cfg(not(feature = "host-pg"))]
        {
            unwrap_or_raise(ChunkContext { ptr: ptr.cast(), ..Default::default() }.try_run()).context.as_ref()
        }
    }
}
crate::pg_safe_fns! {
#[cfg(feature = "testing")]
#[inline]
pub(crate) fn pg_mcxt_allocated(cx: &HostMemCtx) -> usize {
        #[cfg(feature = "host-pg")]
        {
            sift_pg_base::pg::mcxt::mcxt_allocated(cx.as_ptr(), true)
        }
        #[cfg(not(feature = "host-pg"))]
        {
            unwrap_or_raise(ContextAllocated { cx: cx.as_ptr(), ..Default::default() }.try_run()).bytes
        }
    }
}
#[inline]
pub(crate) fn pg_mem_chunk_space<T>(value: &T) -> usize {
    let ptr = core::ptr::from_ref(value).cast_mut();
    #[cfg(all(feature = "host-pg", not(feature = "testing")))]
    {
        let _ = ptr;
        0
    }
    #[cfg(any(not(feature = "host-pg"), feature = "testing"))]
    unsafe {
        #[cfg(all(feature = "host-pg", feature = "testing"))]
        {
            sift_pg_sys::pg::GetMemoryChunkSpace(ptr.cast())
        }
        #[cfg(not(feature = "host-pg"))]
        {
            unwrap_or_raise(ChunkSpace { ptr: ptr.cast(), ..Default::default() }.try_run()).bytes
        }
    }
}
#[inline]
pub(crate) fn pg_mem_sample() {
    crate::bm25_unwrap! {crate::dispatch::MemorySample {}.try_run()};
}
/* ---- Text, float, regex, encoding, TS, options, callback wrappers (op 10..14) ---- */
#[inline]
pub(crate) fn pos_text_slice(doc: &sift_abi::handles::Varlena) -> &[u8] {
    #[cfg(feature = "host-pg")]
    {
        crate::index_access::stored::payload(doc)
    }
    #[cfg(not(feature = "host-pg"))]
    unsafe {
        let c = unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Text; p0: core::ptr::from_ref(doc).cast_mut()).try_run());
        crate::guard::opt_slice(c.p1.cast(), c.i0 as usize)
    }
}
/// The shortest text that reads back as `f`.
#[inline]
pub(crate) fn float_shortest(f: f32) -> String {
    let mut buf = [0u8; 32];
    // SAFETY: the host writes a terminated text of at most 32 bytes.
    crate::bm25_unwrap! {crate::dispatch::Bm25Float { f0: f64::from(f), p0: buf.as_mut_ptr().cast() }.try_run()};
    String::from_utf8_lossy(CStr::from_bytes_until_nul(&buf).map_or(&[], CStr::to_bytes)).into_owned()
}
fn compile_one_regex<'a>(pat: &[u8], loc: c_int) -> Result<(&'a HostRegex, bool), sift_host::SiftError> {
    let mut rmsg = [0u8; 128];
    unsafe {
        let c = pg_leaf!(crate::dispatch::Bm25Regex; i0: 0, p0: pat.as_ptr().cast_mut(), i1: pat.len() as i64, p2: rmsg.as_mut_ptr(), u0: rmsg.len() as u64)
            .try_run()?;
        if c.i2 != 0 {
            let rstr = CStr::from_ptr(rmsg.as_ptr().cast()).to_str().unwrap_or("invalid regex");
            return Err(sift_host::SiftError::syntax(format!(
                "sift query: invalid regular expression: {rstr} at position {loc}"
            )));
        }
        Ok((&*c.p1.cast(), c.b1))
    }
}
pub(crate) fn compile_regex<'a>(slice: &[u8], loc: c_int) -> Result<Option<&'a HostRegex>, sift_host::SiftError> {
    let free_re = |re: &HostRegex| {
        bm25_leaf_run!(crate::dispatch::Bm25Regex; i0: 3, p0: re.as_ptr());
    };
    let (raw_re, backref) = compile_one_regex(slice, loc)?;
    free_re(raw_re);
    if backref {
        return Err(sift_host::SiftError::syntax(format!(
            "sift query: back-references are not supported in a regular expression at position {loc}"
        )));
    }
    let mut opt = 0usize;
    if slice.len() >= 2 && slice[0] == b'(' && slice[1] == b'?' {
        let k = slice[2..].iter().position(|b| !b"cimnpstw".contains(b)).map_or(slice.len(), |p| p + 2);
        if k < slice.len() && slice[k] == b')' {
            opt = k + 1;
        }
    }
    let mut anchored = Vec::with_capacity(slice.len() + 7);
    anchored.extend_from_slice(&slice[..opt]);
    anchored.extend_from_slice(b"^(?:");
    anchored.extend_from_slice(&slice[opt..]);
    anchored.extend_from_slice(b")$");
    let (re, _) = compile_one_regex(&anchored, loc)?;
    let (pc, check_res) = unsafe {
        let pc = match pg_leaf!(crate::dispatch::Bm25Regex; i0: 1, p0: re.as_ptr()).try_run() {
            Ok(pc) => pc,
            Err(e) => {
                free_re(re);
                return Err(e);
            }
        };
        if pc.b0 {
            pg_pfree(pc.p1);
            if (pc.i2 as usize) > SIFT_MAX_TERM_BYTES {
                free_re(re);
                return Ok(None);
            }
        }
        (pc, pg_leaf!(crate::dispatch::Bm25Regex; i0: 4, p0: re.as_ptr()).try_run())
    };
    let _ = pc;
    if let Err(e) = check_res {
        free_re(re);
        return Err(e);
    }
    Ok(Some(re))
}
pub(crate) fn regex_matches(re: Option<&HostRegex>, text: &[u8]) -> Result<bool, sift_host::SiftError> {
    let Some(re) = re else { return Ok(false) };
    let mut rmsg = [0u8; 128];
    unsafe {
        let c = pg_leaf!(crate::dispatch::Bm25Regex; i0: 2, p0: re.as_ptr(), p1: text.as_ptr().cast_mut(), i1: text.len() as i64, p2: rmsg.as_mut_ptr(), u0: rmsg.len() as u64)
            .try_run()?;
        if c.i2 == 2 {
            let rstr = CStr::from_ptr(rmsg.as_ptr().cast()).to_str().unwrap_or("regex error");
            return Err(sift_host::SiftError::new(sift_host::SiftErrorKind::Regex {
                msg: format!("regular expression failed: {rstr}"),
            }));
        }
        Ok(c.i2 == 0)
    }
}
crate::pg_safe_fns! {
pub(crate) fn with_regex_prefix<T>(
    re: &HostRegex,
    use_prefix: impl FnOnce(&[u8]) -> T,
) -> Result<T, sift_host::SiftError> {
        let c = pg_leaf!(crate::dispatch::Bm25Regex; i0: 1, p0: re.as_ptr()).try_run()?;
        if !c.b0 {
            return Ok(use_prefix(&[]));
        }
        let result = use_prefix(crate::guard::opt_slice(c.p1.cast(), c.i3 as usize));
        pg_pfree(c.p1);
        Ok(result)
    }
}
#[inline]
pub(crate) fn sift_bm25_host_is_utf8() -> bool {
    bm25_leaf_run!(crate::dispatch::Bm25Encoding; i0: 0).b0
}
#[inline]
pub(crate) fn sift_bm25_host_check_encoding() -> Result<bool, sift_host::SiftError> {
    Ok(bm25_leaf_try_run!(crate::dispatch::Bm25Encoding; i0: 4)?.b0)
}
#[inline]
pub(crate) fn sift_bm25_host_verify_mbstr_try(src: &[u8]) -> Result<(), sift_host::SiftError> {
    let (text, len) = (src.as_ptr().cast::<c_char>().cast_mut(), src.len() as i64);
    bm25_leaf_try!(crate::dispatch::Bm25Encoding; i0: 6, p0: text.cast::<c_void>(), i1: len)
}
