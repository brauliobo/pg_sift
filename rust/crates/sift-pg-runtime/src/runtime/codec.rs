use crate::c::{sift_host_alloc, sift_host_free};
use crate::codec_policy::SiftCcPolicy;
use crate::runtime::arena::{
    CSiftScope, SIFT_ARENA_ALIGN, SIFT_ERR_CORRUPT, SIFT_ERR_INVALID_PARAM, SIFT_ERR_LIMIT, SIFT_ERR_RANGE,
    SIFT_ERR_UNSUPPORTED, copy_cbytes, fill_arena_full, sift_alloc, sift_util_current_mcxt, sift_util_mcxt_register_cb,
    sift_util_raise, sift_util_scope_get, sift_util_scope_longjmp,
};
use crate::runtime::shm_par::{CShmArena, CShmErr};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CStringInfoData;
use sift_abi::handles::{SiftCc, ZstdCDict, ZstdDDict};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::ErrorText;
use sift_pg_base::string_info;
use sift_pg_f2_storage::storage::codec::blob::{
    CSiftCcScan, sift_rs_cc_decode_bits, sift_rs_cc_decode_strs_into, sift_rs_cc_encode_bits, sift_rs_cc_encode_strs,
    sift_rs_cc_strs_bytes,
};
use sift_pg_f2_storage::storage::codec::core::{
    CSiftCcInfo, RsCcHandle, sift_rs_cc_decode, sift_rs_cc_decode_range, sift_rs_cc_decode_sel, sift_rs_cc_encode,
    sift_rs_cc_filter_live,
};
use sift_pg_sys::pg::StringInfoData;
const CC_UPGRADE_HINT: &CStr = c"Install, on every node that reads the index, the pg_sift release that wrote it (built with lz4 and zstd when a compression algorithm is missing).";
/// Opaque column-chunk handle (`struct SiftCc` in `col/codec/codec.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftCc {
    rs: Option<Box<RsCcHandle>>,
    pub(crate) lazy_blob: *const u8,
    pub(crate) lazy_len: usize,
    pub(crate) lazy_nrows: u32,
    registered: bool,
    pub(crate) arena_owned: bool,
    pub(crate) is_lazy: bool,
}
/// The decoder of a chunk: the one it keeps, or one opened for this call.
enum OpenedChunk<'a> {
    Kept(&'a RsCcHandle),
    Fresh(Box<RsCcHandle>),
}
impl core::ops::Deref for OpenedChunk<'_> {
    type Target = RsCcHandle;
    fn deref(&self) -> &RsCcHandle {
        match self {
            Self::Kept(handle) => handle,
            Self::Fresh(handle) => handle,
        }
    }
}
pub(crate) fn output<T: Copy + Default>(slots: &mut [core::mem::MaybeUninit<T>]) -> &mut [T] {
    slots.fill(core::mem::MaybeUninit::new(T::default()));
    // SAFETY: every slot has just been initialized.
    unsafe { &mut *ptr::slice_from_raw_parts_mut(slots.as_mut_ptr().cast(), slots.len()) }
}
impl CSiftCc {
    fn opened(&self) -> Result<Option<OpenedChunk<'_>>, SiftError> {
        if let Some(handle) = &self.rs {
            return Ok(Some(OpenedChunk::Kept(handle)));
        }
        if !self.is_lazy {
            return Ok(None);
        }
        // SAFETY: the blob of a lazy chunk stays readable as long as the chunk.
        let handle = unsafe {
            RsCcHandle::open(
                sift_pg_base::guard::some_slice(self.lazy_blob, self.lazy_len).ok_or_else(RsCcHandle::missing)?,
                false,
                Some(self.lazy_nrows),
            )
        }?;
        Ok(Some(OpenedChunk::Fresh(handle)))
    }
}
pub(crate) fn with_decoder<T>(
    c: Option<&CSiftCc>,
    body: impl FnOnce(&RsCcHandle) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let opened = c.map_or(Ok(None), CSiftCc::opened)?.ok_or_else(RsCcHandle::missing)?;
    body(&opened)
}
#[inline]
fn errbuf_msg_bytes(eb: &SiftErrBuf) -> &[u8] {
    let msg = eb.text_bytes()[0];
    if msg.is_empty() { b"column chunk codec error" } else { msg }
}

fn errbuf_hint_bytes(eb: &SiftErrBuf) -> &[u8] {
    let hint = eb.text_bytes()[2];
    if hint.is_empty() { CC_UPGRADE_HINT.to_bytes() } else { hint }
}

pub(crate) fn fill_worker_err(dst: &mut CShmErr, st: SiftStatus, eb: &SiftErrBuf) {
    *dst = CShmErr { code: 0, arg0: 0, arg1: 0, msg: [0; 96], hint: ptr::null() };
    let (code, use_hint) = match st {
        SiftStatus::ErrUnsupported => (SIFT_ERR_UNSUPPORTED, true),
        SiftStatus::ErrLimit => (SIFT_ERR_LIMIT, true),
        SiftStatus::ErrInvalidParam => (SIFT_ERR_INVALID_PARAM, false),
        SiftStatus::ErrRange => (SIFT_ERR_RANGE, false),
        _ => (SIFT_ERR_CORRUPT, false),
    };
    dst.code = code;
    dst.hint = if use_hint { CC_UPGRADE_HINT.as_ptr() } else { ptr::null() };
    copy_cbytes(&mut dst.msg, errbuf_msg_bytes(eb));
}
#[cold]
#[inline(never)]
fn cc_raise(st: SiftStatus, eb: &SiftErrBuf) -> ! {
    unsafe {
        let sc = sift_util_scope_get();
        if !sc.is_null() {
            fill_worker_err(&mut *(&*sc).err, st, eb);
            sift_util_scope_longjmp(sc);
        }
        let mut out = SiftErrBuf::default();
        let mapped = match st {
            SiftStatus::ErrUnsupported => {
                out.set_hint(errbuf_hint_bytes(eb));
                SiftStatus::ErrUnsupported
            }
            SiftStatus::ErrLimit => {
                out.set_hint(errbuf_hint_bytes(eb));
                SiftStatus::ErrLimit
            }
            SiftStatus::ErrInvalidParam => SiftStatus::ErrInvalidParam,
            SiftStatus::ErrRange => SiftStatus::ErrRange,
            _ => SiftStatus::ErrCorruptData,
        };
        out.status = mapped as u32;
        out.set_msg(errbuf_msg_bytes(eb));
        sift_util_raise(ptr::null_mut(), mapped, &out);
    }
}
/// The value of `body`, or its error raised once `body` holds nothing any more.
///
/// # Safety
/// The frames up to the caller in C hold only plain values.
fn or_raise<T>(body: impl FnOnce() -> Result<T, SiftError>) -> T {
    let (mut eb, mut value) = (SiftErrBuf::default(), None);
    unsafe {
        let status = crate::guard::run_ffi(&mut eb, || {
            value = Some(body()?);
            Ok(())
        });
        match value {
            Some(value) if status.is_ok() => value,
            value => {
                drop(value);
                cc_raise(status, &eb)
            }
        }
    }
}
/// # Safety
/// `c` is null or a chunk that `sift_cc_open` or its like made, and as [`or_raise`].
fn on_chunk<T>(c: Option<&CSiftCc>, body: impl FnOnce(&RsCcHandle) -> Result<T, SiftError>) -> T {
    or_raise(|| with_decoder(c, body))
}
/// A property of the chunk, or zero without one.
fn property<T: Default>(c: Option<&CSiftCc>, read: impl FnOnce(&RsCcHandle) -> T) -> T {
    match c.map_or(Ok(None), CSiftCc::opened) {
        Ok(handle) => handle.map_or_else(T::default, |handle| read(&handle)),
        Err(error) => or_raise(|| Err(error)),
    }
}
/// Runs `body` in a worker, which cannot raise. False when it failed, with the error in `err`.
pub(crate) fn in_worker(err: &mut CShmErr, body: impl FnOnce() -> Result<(), SiftError>) -> bool {
    *err = CShmErr { code: 0, arg0: 0, arg1: 0, msg: [0; 96], hint: ptr::null() };
    let mut eb = SiftErrBuf::default();
    let status = unsafe { crate::guard::run_ffi(&mut eb, body) };
    if !status.is_ok() {
        fill_worker_err(err, status, &eb);
    }
    status.is_ok()
}
/// As [`in_worker`]. What `body` takes from the arena is given back.
pub(crate) fn in_worker_arena(
    a: &mut CShmArena,
    err: &mut CShmErr,
    body: impl FnOnce() -> Result<(), SiftError>,
) -> bool {
    let mark = a.used;
    let done = in_worker(err, body);
    if done {
        a.used = mark;
    }
    done
}
#[inline]
fn alloc_in_cx_or_raise(cx: &HostMemCtx, bytes: usize, zero: bool) -> *mut u8 {
    let mut eb = SiftErrBuf::default();
    let p = unsafe { sift_host_alloc(cx.as_ptr().cast(), ptr::null_mut(), bytes, 0, zero, &mut eb) };
    if p.is_null() {
        let st = SiftStatus::from_u32(eb.status);
        unsafe { sift_util_raise(ptr::null_mut(), if st.is_ok() { SiftStatus::ErrOom } else { st }, &eb) };
    }
    p
}
unsafe extern "C" fn cc_mcxt_reset_cb(arg: *mut c_void) {
    if let Some(cc) = unsafe { arg.cast::<CSiftCc>().as_mut() } {
        cc.rs = None;
    }
}
/// Adds `bytes` to `out`, in the arena of a worker. False when that is full.
fn append_in_scope(scope: &CSiftScope, out: &mut CStringInfoData, bytes: &[u8]) -> bool {
    let (len, room) = (out.len as usize, out.maxlen as usize);
    unsafe {
        if len + bytes.len() >= room {
            let cap = (2 * room).max(len + bytes.len() + 1);
            let grown = (*scope.arena).alloc(cap, SIFT_ARENA_ALIGN, false).cast::<u8>();
            if grown.is_null() {
                fill_arena_full(&mut *scope.err, &*scope.arena, cap);
                return false;
            }
            sift_pg_base::guard::copy_opt(out.data.cast::<u8>(), grown, len + 1);
            out.data = grown.cast::<c_char>();
            out.maxlen = cap as i32;
        }
        sift_pg_base::guard::copy_opt(bytes.as_ptr(), out.data.cast::<u8>().add(len), bytes.len());
        out.len = (len + bytes.len()) as i32;
        *out.data.add(len + bytes.len()) = 0;
    }
    true
}
/// Adds the chunk that `encode` makes to `out`. False when that is empty.
///
/// # Safety
/// `out` is a live string, and as [`or_raise`].
fn append_or_raise(out: &mut StringInfoData, encode: impl FnOnce() -> Result<Vec<u8>, SiftError>) -> bool {
    unsafe {
        let bytes = or_raise(encode);
        if bytes.is_empty() {
            return false;
        }
        let out = ptr::from_mut(out).cast::<CStringInfoData>();
        let scope = sift_util_scope_get();
        if !scope.is_null() {
            let has_room = append_in_scope(&*scope, &mut *out, &bytes);
            drop(bytes);
            if !has_room {
                sift_util_scope_longjmp(scope);
            }
            return true;
        }
        let appended = string_info::append(out, &bytes);
        drop(bytes);
        if let Err(error) = appended {
            let mut eb = SiftErrBuf::default();
            let status = sift_pg_base::guard::write_error(&mut eb, &error);
            drop(error);
            sift_util_raise(ptr::null_mut(), status, &eb);
        }
        true
    }
}
fn cc_open_common(
    mcxt: Option<&HostMemCtx>,
    blob: Option<&'static [u8]>,
    verify: bool,
    nrows: Option<u32>,
) -> *mut c_void {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let sc = sift_util_scope_get();
        let (c, register_cx) = if sc.is_null() {
            let cx = mcxt.unwrap_or_else(|| &*sift_util_current_mcxt());
            let raw = alloc_in_cx_or_raise(cx, core::mem::size_of::<CSiftCc>(), true);
            (raw.cast::<CSiftCc>(), cx.as_ptr())
        } else if let Some(mcxt) = mcxt {
            let raw = alloc_in_cx_or_raise(mcxt, core::mem::size_of::<CSiftCc>(), true);
            (raw.cast::<CSiftCc>(), ptr::null_mut())
        } else {
            let scope = &*sc;
            let raw = (*scope.arena).alloc(core::mem::size_of::<CSiftCc>(), SIFT_ARENA_ALIGN, true).cast::<u8>();
            if raw.is_null() {
                fill_arena_full(&mut *scope.err, &*scope.arena, core::mem::size_of::<CSiftCc>());
                sift_util_scope_longjmp(sc);
            }
            let cc = raw.cast::<CSiftCc>();
            (&mut *cc).arena_owned = true;
            (cc, ptr::null_mut())
        };
        if !register_cx.is_null() {
            let st = sift_util_mcxt_register_cb(register_cx, cc_mcxt_reset_cb, c.cast(), &mut eb);
            if !st.is_ok() {
                sift_util_raise(ptr::null_mut(), st, &eb);
            }
            (&mut *c).registered = true;
        }
        (&mut *c).rs = Some(or_raise(|| RsCcHandle::open(blob.ok_or_else(RsCcHandle::missing)?, verify, nrows)));
        c.cast()
    }
}
pub fn sift_cc_rs_handle(c: Option<&SiftCc>) -> Option<&RsCcHandle> {
    unsafe { (&*c?.as_ptr().cast::<CSiftCc>()).rs.as_deref() }
}
pub unsafe extern "C" fn sift_cc_open(mcxt: *mut HostMemCtx, blob: *const u8, len: usize, verify: bool) -> *mut c_void {
    cc_open_common(unsafe { mcxt.as_ref() }, unsafe { sift_pg_base::guard::some_slice(blob, len) }, verify, None)
}
pub unsafe extern "C" fn sift_cc_open_rows(
    mcxt: *mut HostMemCtx,
    blob: *const u8,
    len: usize,
    verify: bool,
    nrows: u32,
) -> *mut c_void {
    cc_open_common(unsafe { mcxt.as_ref() }, unsafe { sift_pg_base::guard::some_slice(blob, len) }, verify, Some(nrows))
}
pub unsafe extern "C" fn sift_cc_close(c: *mut SiftCc) {
    if c.is_null() {
        return;
    }
    unsafe {
        let cc = &mut *c.cast::<CSiftCc>();
        cc.rs = None;
        if cc.arena_owned || cc.registered {
            return;
        }
        sift_host_free(c);
    }
}
pub extern "C" fn sift_cc_kind(c: Option<&SiftCc>) -> i32 {
    property(c.map(|c| unsafe { &*ptr::from_ref(c).cast::<CSiftCc>() }), |h| h.chunk.kind() as i32)
}
pub extern "C" fn sift_cc_nrows(c: Option<&SiftCc>) -> u32 {
    property(c.map(|c| unsafe { &*ptr::from_ref(c).cast::<CSiftCc>() }), |h| h.chunk.nrows())
}
pub extern "C" fn sift_cc_min(c: Option<&SiftCc>) -> i64 {
    property(c.map(|c| unsafe { &*ptr::from_ref(c).cast::<CSiftCc>() }), |h| h.chunk.min())
}
pub extern "C" fn sift_cc_max(c: Option<&SiftCc>) -> i64 {
    property(c.map(|c| unsafe { &*ptr::from_ref(c).cast::<CSiftCc>() }), |h| h.chunk.max())
}
pub extern "C" fn sift_cc_tag(c: Option<&SiftCc>) -> u8 {
    property(c.map(|c| unsafe { &*ptr::from_ref(c).cast::<CSiftCc>() }), |h| h.chunk.tag() as u8)
}
pub extern "C" fn sift_cc_order(c: Option<&SiftCc>) -> c_int {
    property(c.map(|c| unsafe { &*ptr::from_ref(c).cast::<CSiftCc>() }), |h| h.chunk.order().as_i32())
}
pub unsafe extern "C" fn sift_cc_encode(
    out: *mut StringInfoData,
    kind: i32,
    keys: *const i64,
    n: u32,
    nulls: *const u64,
    pol: *const SiftCcPolicy,
    info: *mut CSiftCcInfo,
) {
    unsafe {
        append_or_raise(&mut *out, || {
            if n != 0 && keys.is_null() {
                return Err(SiftError::invalid("sift_cc_encode: null keys pointer"));
            }
            let count = i32::try_from(n).map_err(|_| {
                SiftError::limit(
                    format!("too many rows for one column chunk: {n}"),
                    "Split rows across multiple granules.",
                )
            })?;
            let keys = sift_pg_base::view::slice_i32(keys, count);
            let nulls =
                (!nulls.is_null() && n != 0).then(|| sift_pg_base::view::slice_i32(nulls, n.div_ceil(64) as i32));
            let (bytes, stats) = sift_rs_cc_encode(kind, keys, nulls, pol.as_ref())?;
            if !info.is_null() {
                info.write(stats);
            }
            Ok(bytes)
        })
    };
}
macro_rules! cc_on_chunk {
    ($c:expr, |$h:ident| $body:expr) => {
        unsafe { on_chunk($c.cast::<CSiftCc>().as_ref(), |$h| $body) }
    };
}
pub unsafe extern "C" fn sift_cc_decode(c: *const SiftCc, dst: *mut i64) {
    cc_on_chunk!(c, |h| sift_rs_cc_decode(h, output(sift_pg_base::view::counted_mut(dst.cast(), h.rows()))));
}
pub unsafe extern "C" fn sift_cc_decode_head(c: *const SiftCc, w: u32, dst: *mut i64) {
    cc_on_chunk!(c, |h| h
        .decode_head(w, output(sift_pg_base::view::counted_mut(dst.cast(), h.rows().min(w as usize)))));
}
pub unsafe extern "C" fn sift_cc_decode_u32(c: *const SiftCc, dst: *mut u32) {
    cc_on_chunk!(c, |h| h.decode_u32(output(sift_pg_base::view::counted_mut(dst.cast(), h.rows()))));
}
pub unsafe extern "C" fn sift_cc_decode_f8(c: *const SiftCc, dst: *mut f64) {
    cc_on_chunk!(c, |h| h.decode_f8(output(sift_pg_base::view::counted_mut(dst.cast(), h.rows()))));
}
pub unsafe extern "C" fn sift_cc_decode_range(c: *const SiftCc, start: u32, n: u32, dst: *mut i64) {
    cc_on_chunk!(c, |h| sift_rs_cc_decode_range(
        h,
        start,
        output(sift_pg_base::view::counted_mut(dst.cast(), n as usize))
    ));
}
pub unsafe extern "C" fn sift_cc_decode_sel(c: *const SiftCc, idx: *const u32, m: u32, dst: *mut i64) {
    cc_on_chunk!(c, |h| sift_rs_cc_decode_sel(
        h,
        sift_pg_base::guard::some_slice(idx, m as usize).unwrap_or_default(),
        output(sift_pg_base::view::counted_mut(dst.cast(), m as usize)),
    ));
}
pub extern "C" fn sift_cc_get(c: Option<&SiftCc>, row: u32) -> i64 {
    on_chunk(c.map(|c| unsafe { &*ptr::from_ref(c).cast::<CSiftCc>() }), |h| h.chunk.get(row))
}
pub unsafe extern "C" fn sift_cc_decode_off32(c: *const SiftCc, dst: *mut u32) -> bool {
    cc_on_chunk!(c, |h| h.decode_off32(output(sift_pg_base::view::counted_mut(dst.cast(), h.rows()))))
}
pub unsafe extern "C" fn sift_cc_filter(c: *const SiftCc, lo: i64, hi: i64, bits: *mut u64) {
    cc_on_chunk!(c, |h| sift_rs_cc_filter_live(
        h,
        lo,
        hi,
        output(sift_pg_base::view::counted_mut(bits.cast(), h.filter_words())),
    ));
}
pub unsafe extern "C" fn sift_cc_sum(c: *const SiftCc, bits: *const u64, sum: *mut i64) -> u64 {
    unsafe {
        let (count, total) = on_chunk(c.cast::<CSiftCc>().as_ref(), |h| {
            h.chunk.sum(sift_pg_base::guard::some_slice(bits, h.rows().div_ceil(64)).filter(|v| !v.is_empty()))
        });
        sift_pg_base::guard::write_opt(sum, total);
        count
    }
}
fn encode_strings<'a>(
    n: u32,
    offsets: Option<&[u32]>,
    data: impl FnOnce(usize) -> Option<&'a [u8]>,
    pol: Option<&SiftCcPolicy>,
    scan: Option<&mut CSiftCcScan>,
    dict: Option<&ZstdCDict>,
) -> Result<Vec<u8>, SiftError> {
    let offsets =
        if n == 0 { &[0u32][..] } else { offsets.ok_or_else(|| SiftError::invalid("missing string offsets"))? };
    let len = *offsets.last().ok_or_else(|| SiftError::invalid("empty string offsets"))? as usize;
    let data = if len == 0 { &[][..] } else { data(len).ok_or_else(|| SiftError::invalid("missing string data"))? };
    sift_rs_cc_encode_strs(offsets, data, pol, scan, dict)
}
macro_rules! encode_strs_into {
    ($out:expr, $off:expr, $bytes:expr, $n:expr, $pol:expr, $scan:expr, $dict:expr) => {
        unsafe {
            append_or_raise(&mut *$out, || {
                encode_strings(
                    $n,
                    sift_pg_base::guard::some_slice($off, if $n == 0 { 0 } else { $n as usize + 1 }),
                    |len| sift_pg_base::guard::some_slice($bytes.cast(), len),
                    $pol.as_ref(),
                    $scan,
                    $dict,
                )
            })
        }
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cc_encode_strs(
    out: *mut StringInfoData,
    off: *const u32,
    bytes: *const c_char,
    n: u32,
    pol: *const SiftCcPolicy,
    scan: *mut CSiftCcScan,
) {
    encode_strs_into!(out, off, bytes, n, pol, scan.as_mut(), None);
}
pub unsafe extern "C" fn sift_cc_encode_strs_dict(
    out: *mut StringInfoData,
    off: *const u32,
    bytes: *const c_char,
    n: u32,
    pol: *const SiftCcPolicy,
    cdict: *const ZstdCDict,
) -> bool {
    !cdict.is_null() && encode_strs_into!(out, off, bytes, n, pol, None, cdict.as_ref())
}
pub unsafe extern "C" fn sift_cc_strs_bytes(blob: *const u8, len: usize, n: u32) -> u32 {
    let mut total = 0u32;
    unsafe {
        or_raise(|| {
            sift_rs_cc_strs_bytes(sift_pg_base::guard::some_slice(blob, len).ok_or_else(RsCcHandle::missing)?, n)
                .map(|size| total = size)
        })
    };
    total
}
/// The bytes that the offsets and the text of `n` strings take.
pub(crate) fn strs_room(total: u32, n: u32, min_n: u32, min_bytes: usize) -> (usize, usize) {
    (size_of::<u32>() * (n.max(min_n) as usize + 1), (total as usize + 1).max(min_bytes))
}
pub(crate) fn decode_strs_blob(
    blob: Option<&[u8]>,
    n: u32,
    ddict: Option<&ZstdDDict>,
    off: &mut [core::mem::MaybeUninit<u32>],
    bytes: &mut [core::mem::MaybeUninit<u8>],
) -> Result<(), SiftError> {
    sift_rs_cc_decode_strs_into(blob.ok_or_else(RsCcHandle::missing)?, n, ddict, output(off), output(bytes))
}
pub(crate) fn decode_bits_blob(
    blob: Option<&[u8]>,
    nbits: u32,
    words: &mut [core::mem::MaybeUninit<u64>],
) -> Result<(), SiftError> {
    sift_rs_cc_decode_bits(blob.ok_or_else(RsCcHandle::missing)?, nbits, output(words))
}
pub unsafe extern "C" fn sift_cc_decode_strs_dict(
    mcxt: *mut HostMemCtx,
    blob: *const u8,
    len: usize,
    n: u32,
    min_n: u32,
    min_bytes: usize,
    off: *mut *mut u32,
    bytes: *mut *mut c_char,
    ddict: *const ZstdDDict,
) {
    unsafe {
        let total = sift_cc_strs_bytes(blob, len, n);
        let (obytes, bcap) = strs_room(total, n, min_n, min_bytes);
        let alloc = |bytes| match mcxt.as_ref() {
            None => sift_alloc(bytes),
            Some(cx) => alloc_in_cx_or_raise(cx, bytes, false),
        };
        let (o, b) = (alloc(obytes).cast::<u32>(), alloc(bcap).cast::<c_char>());
        or_raise(|| {
            decode_strs_blob(
                sift_pg_base::guard::some_slice(blob, len),
                n,
                ddict.as_ref(),
                sift_pg_base::view::counted_mut(o.cast(), n as usize + 1),
                sift_pg_base::view::counted_mut(b.cast(), bcap),
            )
        });
        *off = o;
        *bytes = b;
    }
}
pub unsafe extern "C" fn sift_cc_decode_strs(
    mcxt: *mut HostMemCtx,
    blob: *const u8,
    len: usize,
    n: u32,
    min_n: u32,
    min_bytes: usize,
    off: *mut *mut u32,
    bytes: *mut *mut c_char,
) {
    unsafe { sift_cc_decode_strs_dict(mcxt, blob, len, n, min_n, min_bytes, off, bytes, ptr::null()) };
}
pub unsafe extern "C" fn sift_cc_decode_strs_into(
    blob: *const u8,
    len: usize,
    n: u32,
    off: *mut u32,
    bytes: *mut c_char,
    capacity: usize,
) {
    unsafe {
        or_raise(|| {
            decode_strs_blob(
                sift_pg_base::guard::some_slice(blob, len),
                n,
                None,
                sift_pg_base::view::counted_mut(off.cast(), n as usize + 1),
                sift_pg_base::view::counted_mut(bytes.cast(), capacity),
            )
        })
    };
}
pub unsafe extern "C" fn sift_cc_encode_bits(
    out: *mut StringInfoData,
    words: *const u64,
    nbits: u32,
    pol: *const SiftCcPolicy,
) {
    unsafe {
        append_or_raise(&mut *out, || {
            sift_rs_cc_encode_bits(
                sift_pg_base::guard::some_slice(words, (nbits as usize).div_ceil(64)).unwrap_or_default(),
                nbits,
                pol.as_ref(),
            )
        })
    };
}
pub unsafe extern "C" fn sift_cc_decode_bits(blob: *const u8, len: usize, nbits: u32, words: *mut u64) {
    unsafe {
        or_raise(|| {
            decode_bits_blob(
                sift_pg_base::guard::some_slice(blob, len),
                nbits,
                sift_pg_base::view::counted_mut(words.cast(), (nbits as usize).div_ceil(64)),
            )
        })
    };
}
