//! Live C-ABI cutover for `src/col/shred/shred.c` (`sift_shred_*` state machine).
//!
//! Compiled under both `host-pg` and `host-embed`. On PostgreSQL, fallible entry
//! points are invoked through thin `SIFT_RS_CALL` trampolines in
//! `src/col/shred/r3_shred_pg.c` so `ereport(ERROR)` never unwinds across Rust.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::AtomicBool;
use sift_abi::col::SIFT_COLTAG_NONE;
use sift_abi::col::SIFT_COLTAG_UNKNOWN;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_shred::hash::sift_fib64;

use crate::am_table_ffi::f1_dict::SiftCDictC;
use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_realloc};
use crate::flip3_f2_storage::shred_spec_ffi::{CSiftShredNode, CSiftShredSpec};

pub const SIFT_SHRED_MAX_STEPS: usize = 16;
pub(crate) const MAX_FRAMES: usize = 2 * SIFT_SHRED_MAX_STEPS + 2;
pub(crate) const SIFT_SHRED_DEFAULT_ELEMS: u32 = 1 << 20;
pub(crate) const SIFT_SHRED_DEFAULT_BYTES: u32 = 16 << 20;
pub(crate) const SIFT_SHRED_DEFAULT_KEYS: u32 = 65_536;
pub(crate) const SIFT_SHRED_MAX_KEY_BYTES: i64 = 255;
pub(crate) const SIFT_SHRED_NO_KEY: u32 = u32::MAX;
const SIFT_SHRED_RETAIN: u32 = 64 * 1024;
const PAY_HT_MIN_PAYLOADS: u32 = 16;
const PAY_STANDALONE_MIN: u32 = 8193;

pub const SIFT_SHRED_BOOL: c_int = 0;
pub const SIFT_SHRED_INT2: c_int = 1;
pub const SIFT_SHRED_INT4: c_int = 2;
pub const SIFT_SHRED_INT8: c_int = 3;
pub const SIFT_SHRED_FLOAT4: c_int = 4;
pub const SIFT_SHRED_FLOAT8: c_int = 5;
pub const SIFT_SHRED_TEXT: c_int = 6;
pub const SIFT_SHRED_ASTEXT: c_int = 7;

pub const SIFT_SHRED_ABSENT: u8 = 0;
pub const SIFT_SHRED_NULL: u8 = 1;
pub const SIFT_SHRED_VALUE: u8 = 2;
pub const SIFT_SHRED_OVERFLOW: u8 = 3;

pub const SIFT_SHRED_OVF_SHAPE: u32 = 0x01;
pub const SIFT_SHRED_OVF_TYPE: u32 = 0x02;
pub const SIFT_SHRED_OVF_RANGE: u32 = 0x04;
pub const SIFT_SHRED_OVF_LENGTH: u32 = 0x08;
pub const SIFT_SHRED_OVF_TRUNC: u32 = 0x10;
pub const SIFT_SHRED_OVF_KEYS: u32 = 0x20;

pub(crate) const SIFT_SHRED_MAP: c_int = 2;
pub(crate) const N_OBJ: c_int = 0;
pub(crate) const N_LEAF: c_int = 1;
pub(crate) const N_LIST: c_int = 2;
pub(crate) const N_MAP: c_int = 3;

pub const SIFT_SHRED_SKIP: c_int = 0;
pub const SIFT_SHRED_TAKE: c_int = 1;
pub const SIFT_SHRED_STOP: c_int = 2;

pub const SIFT_SHRED_T_NONE: c_int = 0;
pub const SIFT_SHRED_T_LEAF: c_int = 1;
pub const SIFT_SHRED_T_LIST: c_int = 2;
pub const SIFT_SHRED_T_ELEM: c_int = 3;
pub const SIFT_SHRED_T_OBJECT: c_int = 4;

/// Testing GUC variable previously defined in `src/col/shred/shred.c`.
///
/// Backed by an `AtomicBool` (identical 1-byte writable C `bool` ABI in `.bss`)
/// so no Rust-owned `static mut` exists; re-exposed via `extern "C"` for in-crate readers.
#[unsafe(export_name = "sift_test_no_roots")]
pub static SIFT_TEST_NO_ROOTS_STORAGE: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    pub static sift_test_no_roots: bool;
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredStr {
    pub off: u32,
    pub len: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub union CSiftShredVal {
    pub i: i64,
    pub f: f64,
    pub s: CSiftShredStr,
}

impl core::fmt::Debug for CSiftShredVal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // SAFETY: `i` is always valid to inspect as 64 raw bits.
        f.debug_struct("CSiftShredVal")
            .field("bits", &unsafe { self.i })
            .finish()
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredCol {
    pub state: *mut u8,
    pub val: *mut CSiftShredVal,
    pub tag: *mut u8,
    pub ovf: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredGroup {
    pub n: u32,
    pub pn: u32,
    pub end: *mut u32,
    pub lstate: *mut u8,
    pub ltag: *mut u8,
    pub keyid: *mut u32,
    pub cap: u32,
    pub pcap: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredPay {
    pub key: i32,
    pub slot: u32,
    pub off: u32,
    pub len: u32,
    pub tag: u8,
    pub hslot: u32,
    pub ptr: *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredDoc {
    pub col: *mut CSiftShredCol,
    pub grp: *mut CSiftShredGroup,
    pub text: *mut c_char,
    pub ntext: u32,
    pub textcap: u32,
    pub nelems: u32,
    pub pay: *mut CSiftShredPay,
    pub npay: u32,
    pub paycap: u32,
    pub pay_ht: *mut u32,
    pub pay_ht_cap: u32,
    pub paytext: *mut c_char,
    pub npaytext: u32,
    pub paytextcap: u32,
    pub pay_own_bytes: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredLimits {
    pub max_elems: u32,
    pub max_bytes: u32,
    pub max_keys: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredFrame {
    pub node: *const CSiftShredNode,
    pub pending: *const CSiftShredNode,
    pub keyid: u32,
    pub matched: u32,
    pub truncated: bool,
    pub ev: *const c_void,
    pub evtag: u8,
}

pub type PayFn = unsafe extern "C" fn(ev: *const c_void, len: *mut u32) -> *const c_char;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShred {
    pub spec: *const CSiftShredSpec,
    pub doc: CSiftShredDoc,
    pub dict: *mut SiftCDictC,
    pub limits: CSiftShredLimits,
    pub mcxt: *mut HostMemCtx,
    pub dict_cx: *mut HostMemCtx,
    pub frames: *mut CSiftShredFrame,
    pub nframes: c_int,
    pub maxframes: c_int,
    pub root_done: bool,
    pub docdepth: c_int,
    pub any_length: bool,
    pub evtag: u8,
    pub ev: *const c_void,
    pub pay_fn: Option<PayFn>,
}

const _: () = assert!(core::mem::size_of::<CSiftShredVal>() == 8);
const _: () = assert!(core::mem::size_of::<CSiftShredCol>() == 32);
const _: () = assert!(core::mem::size_of::<CSiftShredGroup>() == 48);
const _: () = assert!(core::mem::size_of::<CSiftShredPay>() == 32);
const _: () = assert!(core::mem::size_of::<CSiftShredDoc>() == 96);
const _: () = assert!(core::mem::size_of::<CSiftShredLimits>() == 12);
const _: () = assert!(core::mem::size_of::<CSiftShredFrame>() == 48);
const _: () = assert!(core::mem::size_of::<CSiftShred>() == 192);

#[cfg(feature = "host-pg")]
unsafe extern "C" {
    fn sift_r3_shred_ctx_create(
        parent: *mut HostMemCtx,
        name: *const c_char,
        cached: bool,
        small: bool,
        out: *mut *mut HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_shred_ctx_delete(cx: *mut HostMemCtx);
    fn sift_r3_shred_limit(which: c_int, def: u32) -> u32;
    fn sift_r3_shred_call_pay_fn(
        pay_fn: PayFn,
        ev: *const c_void,
        len_out: *mut u32,
        bytes_out: *mut *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[cfg(not(feature = "host-pg"))]
unsafe extern "C" {
    fn AllocSetContextCreate(
        parent: *mut HostMemCtx,
        name: *const c_char,
        min: usize,
        init: usize,
        max: usize,
    ) -> *mut HostMemCtx;
    fn MemoryContextDelete(cx: *mut HostMemCtx);
}

#[inline]
pub(crate) const fn is_numeric(ty: c_int) -> bool {
    ty >= SIFT_SHRED_INT2 && ty <= SIFT_SHRED_FLOAT8
}

#[inline]
pub(crate) const fn is_textual(ty: c_int) -> bool {
    ty == SIFT_SHRED_TEXT || ty == SIFT_SHRED_ASTEXT
}

#[inline]
pub(crate) fn alloc_in(
    cx: *mut HostMemCtx,
    bytes: usize,
    zero: bool,
) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` catches host OOM/errors in `eb`.
    let p = unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), 8, zero, &mut eb) };
    if p.is_null() {
        return Err(SiftError::from_err_buf(
            SiftStatus::from_u32(eb.status),
            &eb,
        ));
    }
    Ok(p)
}

#[inline]
pub(crate) fn regrow(
    sh: &CSiftShred,
    p: *mut c_void,
    size: usize,
) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: either reallocates `p` or allocates in `sh.mcxt` with host error capture.
    let q = unsafe {
        if p.is_null() {
            sift_host_alloc(sh.mcxt, ptr::null_mut(), size.max(1), 8, false, &mut eb)
        } else {
            sift_host_realloc(p, ptr::null_mut(), size.max(1), &mut eb)
        }
    };
    if q.is_null() {
        return Err(SiftError::from_err_buf(
            SiftStatus::from_u32(eb.status),
            &eb,
        ));
    }
    Ok(q)
}

pub(crate) fn ctx_create(
    parent: *mut HostMemCtx,
    name: &core::ffi::CStr,
    cached: bool,
    small: bool,
) -> Result<*mut HostMemCtx, SiftError> {
    #[cfg(feature = "host-pg")]
    {
        let mut out: *mut HostMemCtx = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: `sift_r3_shred_ctx_create` wraps `AllocSetContextCreate` in `SIFT_HOST_TRY`.
            unsafe { sift_r3_shred_ctx_create(parent, name.as_ptr(), cached, small, &mut out, eb) }
        })?;
        Ok(out)
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (cached, small);
        // SAFETY: `AllocSetContextCreate` is provided by `sqlite/host/host.c`.
        let out = unsafe { AllocSetContextCreate(parent, name.as_ptr(), 0, 0, 0) };
        if out.is_null() {
            return Err(SiftError::Oom {
                msg: "out of memory creating shredder context".to_owned(),
                hint: String::new(),
            });
        }
        Ok(out)
    }
}

pub(crate) fn ctx_delete(cx: *mut HostMemCtx) {
    if cx.is_null() {
        return;
    }
    #[cfg(feature = "host-pg")]
    // SAFETY: `cx` was created by `sift_r3_shred_ctx_create`.
    unsafe {
        sift_r3_shred_ctx_delete(cx);
    }
    #[cfg(not(feature = "host-pg"))]
    // SAFETY: `cx` was created by `AllocSetContextCreate`.
    unsafe {
        MemoryContextDelete(cx);
    }
}

fn call_pay_fn(pay_fn: PayFn, ev: *const c_void) -> Result<(*const c_char, u32), SiftError> {
    #[cfg(feature = "host-pg")]
    {
        let mut len = 0u32;
        let mut bytes: *const c_char = ptr::null();
        crate::guard::host_try(|eb| {
            // SAFETY: `sift_r3_shred_call_pay_fn` runs `pay_fn(ev, &len)` under `SIFT_HOST_TRY`.
            unsafe { sift_r3_shred_call_pay_fn(pay_fn, ev, &mut len, &mut bytes, eb) }
        })?;
        Ok((bytes, len))
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let mut len = 0u32;
        // SAFETY: embedded caller guarantees `pay_fn` is callable with `ev`.
        let bytes = unsafe { pay_fn(ev, &mut len) };
        Ok((bytes, len))
    }
}

pub(crate) fn shred_limit_u32(which: c_int, def: u32) -> u32 {
    #[cfg(feature = "host-pg")]
    {
        // SAFETY: reads `sift.test_limits` for shredder limits via C `sift_limit` macro.
        unsafe { sift_r3_shred_limit(which, def) }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = which;
        def
    }
}

fn grown_cap(cur: u32, need: u32) -> u32 {
    let mut cap = 16u64.max(u64::from(cur) * 2);
    while cap < u64::from(need) {
        cap *= 2;
    }
    cap.min(u64::from(u32::MAX)) as u32
}

pub(crate) fn pay_hash(key: i32, slot: u32) -> u32 {
    let packed = (u64::from(key as u32) << 32) | u64::from(slot);
    (sift_fib64(packed) >> 32) as u32
}

unsafe fn reserve_elems(sh: &mut CSiftShred, g: usize, need: u32) -> Result<(), SiftError> {
    // SAFETY: caller guarantees `sh.spec` and `sh.doc` arrays are valid for `g < ngroups`.
    unsafe {
        let gr = &mut *sh.doc.grp.add(g);
        if need <= gr.cap {
            return Ok(());
        }
        let gd = &*(*sh.spec).groups.add(g);
        let cap = grown_cap(gr.cap, need);
        let cap_sz = cap as usize;
        for i in 0..(gd.ncols.max(0) as usize) {
            let ci = *gd.cols.add(i) as usize;
            let col = &mut *sh.doc.col.add(ci);
            col.state = regrow(sh, col.state.cast(), cap_sz)?.cast();
            col.tag = regrow(sh, col.tag.cast(), cap_sz)?.cast();
            col.val = regrow(
                sh,
                col.val.cast(),
                cap_sz * core::mem::size_of::<CSiftShredVal>(),
            )?
            .cast();
        }
        if gd.kind == SIFT_SHRED_MAP {
            gr.keyid = regrow(sh, gr.keyid.cast(), cap_sz * core::mem::size_of::<u32>())?.cast();
        }
        gr.cap = cap;
    }
    Ok(())
}

unsafe fn reserve_parents(sh: &mut CSiftShred, g: usize, need: u32) -> Result<(), SiftError> {
    // SAFETY: caller guarantees `g < ngroups`.
    unsafe {
        let gr = &mut *sh.doc.grp.add(g);
        if need <= gr.pcap {
            return Ok(());
        }
        let cap = grown_cap(gr.pcap, need);
        let cap_sz = cap as usize;
        gr.end = regrow(sh, gr.end.cast(), cap_sz * core::mem::size_of::<u32>())?.cast();
        gr.lstate = regrow(sh, gr.lstate.cast(), cap_sz)?.cast();
        gr.ltag = regrow(sh, gr.ltag.cast(), cap_sz)?.cast();
        gr.pcap = cap;
    }
    Ok(())
}

pub(crate) unsafe fn open_element(
    sh: &mut CSiftShred,
    g: usize,
    keyid: u32,
) -> Result<(), SiftError> {
    // SAFETY: `g < ngroups` and all spec/doc pointers are initialized.
    unsafe {
        let i = (*sh.doc.grp.add(g)).n;
        reserve_elems(sh, g, i + 1)?;
        let gd = &*(*sh.spec).groups.add(g);
        let idx = i as usize;
        for k in 0..(gd.ncols.max(0) as usize) {
            let ci = *gd.cols.add(k) as usize;
            let col = &mut *sh.doc.col.add(ci);
            *col.state.add(idx) = SIFT_SHRED_ABSENT;
            *col.tag.add(idx) = SIFT_COLTAG_UNKNOWN;
            (*col.val.add(idx)).i = 0;
        }
        let gr = &mut *sh.doc.grp.add(g);
        if gd.kind == SIFT_SHRED_MAP {
            *gr.keyid.add(idx) = keyid;
        }
        gr.n = i + 1;
        for k in 0..(gd.nchildren.max(0) as usize) {
            let ch_idx = *gd.children.add(k) as usize;
            reserve_parents(sh, ch_idx, i + 1)?;
            let ch = &mut *sh.doc.grp.add(ch_idx);
            *ch.end.add(idx) = ch.n;
            *ch.lstate.add(idx) = SIFT_SHRED_ABSENT;
            *ch.ltag.add(idx) = SIFT_COLTAG_UNKNOWN;
            ch.pn = i + 1;
        }
    }
    Ok(())
}

unsafe fn release_buf<T>(buf: &mut *mut T, cap: &mut u32, retain: u32) {
    if *cap <= retain {
        return;
    }
    if !buf.is_null() {
        // SAFETY: buffer was allocated in `sh.mcxt` via `sift_host_alloc`/`realloc`.
        unsafe { sift_host_free((*buf).cast()) };
    }
    *buf = ptr::null_mut();
    *cap = 0;
}

pub(crate) unsafe fn release_large(sh: &mut CSiftShred) {
    // SAFETY: `sh.spec` and `sh.doc` arrays are valid.
    unsafe {
        let ngroups = (*sh.spec).ngroups.max(0) as usize;
        for g in 0..ngroups {
            let gr = &mut *sh.doc.grp.add(g);
            let gd = &*(*sh.spec).groups.add(g);
            if gr.cap > SIFT_SHRED_RETAIN {
                for i in 0..(gd.ncols.max(0) as usize) {
                    let ci = *gd.cols.add(i) as usize;
                    let col = &mut *sh.doc.col.add(ci);
                    sift_host_free(col.state.cast());
                    sift_host_free(col.tag.cast());
                    sift_host_free(col.val.cast());
                    col.state = ptr::null_mut();
                    col.tag = ptr::null_mut();
                    col.val = ptr::null_mut();
                }
                if !gr.keyid.is_null() {
                    sift_host_free(gr.keyid.cast());
                }
                gr.keyid = ptr::null_mut();
                gr.cap = 0;
            }
            if gr.pcap > SIFT_SHRED_RETAIN {
                sift_host_free(gr.end.cast());
                sift_host_free(gr.lstate.cast());
                sift_host_free(gr.ltag.cast());
                gr.end = ptr::null_mut();
                gr.lstate = ptr::null_mut();
                gr.ltag = ptr::null_mut();
                gr.pcap = 0;
            }
        }
        release_buf(
            &mut sh.doc.text,
            &mut sh.doc.textcap,
            SIFT_SHRED_RETAIN * 16,
        );
        release_buf(&mut sh.doc.pay, &mut sh.doc.paycap, SIFT_SHRED_RETAIN);
        release_buf(
            &mut sh.doc.paytext,
            &mut sh.doc.paytextcap,
            SIFT_SHRED_RETAIN * 16,
        );
    }
}

unsafe fn pay_ht_insert(doc: &mut CSiftShredDoc, idx: u32) {
    // SAFETY: `doc.pay_ht` is a power-of-two array of `doc.pay_ht_cap` entries; `idx < doc.npay`.
    unsafe {
        let p = &mut *doc.pay.add(idx as usize);
        let mask = doc.pay_ht_cap - 1;
        let mut at = pay_hash(p.key, p.slot) & mask;
        while *doc.pay_ht.add(at as usize) != 0 {
            let q = &*doc.pay.add((*doc.pay_ht.add(at as usize) - 1) as usize);
            if q.key == p.key && q.slot == p.slot {
                break;
            }
            at = (at + 1) & mask;
        }
        *doc.pay_ht.add(at as usize) = idx + 1;
        p.hslot = at;
    }
}

pub(crate) unsafe fn pay_ht_reset(doc: &mut CSiftShredDoc) {
    if doc.pay_ht.is_null() {
        return;
    }
    if doc.pay_ht_cap > SIFT_SHRED_RETAIN {
        // SAFETY: `doc.pay_ht` was allocated via `regrow`.
        unsafe { sift_host_free(doc.pay_ht.cast()) };
        doc.pay_ht = ptr::null_mut();
        doc.pay_ht_cap = 0;
        return;
    }
    for i in 0..(doc.npay as usize) {
        // SAFETY: `doc.pay[i].hslot < doc.pay_ht_cap`.
        unsafe {
            let hslot = (*doc.pay.add(i)).hslot as usize;
            *doc.pay_ht.add(hslot) = 0;
        }
    }
}

unsafe fn pay_ht_grow(sh: &mut CSiftShred) -> Result<(), SiftError> {
    let mut cap = 64u32.max(sh.doc.pay_ht_cap);
    while cap < sh.doc.npay.saturating_mul(2) {
        cap *= 2;
    }
    let bytes = (cap as usize) * core::mem::size_of::<u32>();
    let new_ht = regrow(sh, sh.doc.pay_ht.cast(), bytes)?.cast::<u32>();
    // SAFETY: `new_ht` has `cap` writable `u32` slots.
    unsafe {
        ptr::write_bytes(new_ht, 0, cap as usize);
        sh.doc.pay_ht = new_ht;
        sh.doc.pay_ht_cap = cap;
        for i in 0..sh.doc.npay {
            pay_ht_insert(&mut sh.doc, i);
        }
    }
    Ok(())
}

fn pay_limit_err() -> SiftError {
    SiftError::limit(
        format!(
            "sift shred: the values of a document its columns cannot hold need more than {} bytes",
            PG_MAX_ALLOC_SIZE
        ),
        "Take the paths of those values out of the declared paths, or store them in smaller documents.",
    )
}

fn pay_grow(
    sh: &CSiftShred,
    p: *mut c_void,
    cap: &mut u32,
    min: usize,
    need: usize,
    width: usize,
) -> Result<*mut c_void, SiftError> {
    let limit = PG_MAX_ALLOC_SIZE / width;
    if need > limit {
        return Err(pay_limit_err());
    }
    let grown = min.max((*cap as usize) * 2).max(need).min(limit);
    let q = regrow(sh, p, grown * width)?;
    *cap = grown as u32;
    Ok(q)
}

pub(crate) unsafe fn pay_keep(
    sh: &mut CSiftShred,
    ev: *const c_void,
    key: i32,
    slot: u32,
    tag: u8,
) -> Result<(), SiftError> {
    let Some(pay_fn) = sh.pay_fn else {
        return Ok(());
    };
    if ev.is_null() || tag == SIFT_COLTAG_UNKNOWN || tag == SIFT_COLTAG_NONE {
        return Ok(());
    }
    let (bytes, len) = call_pay_fn(pay_fn, ev)?;
    let total = (sh.doc.npaytext as u64)
        .saturating_add(sh.doc.pay_own_bytes)
        .saturating_add(u64::from(len));
    if total > PG_MAX_ALLOC_SIZE as u64 {
        // SAFETY: `bytes` was palloc'd by `pay_fn`.
        unsafe { sift_host_free(bytes.cast_mut().cast()) };
        return Err(pay_limit_err());
    }
    if sh.doc.npay == sh.doc.paycap {
        let mut cap = sh.doc.paycap;
        let q = match pay_grow(
            sh,
            sh.doc.pay.cast(),
            &mut cap,
            16,
            (sh.doc.npay as usize) + 1,
            core::mem::size_of::<CSiftShredPay>(),
        ) {
            Ok(q) => q,
            Err(e) => {
                // SAFETY: free serialized bytes before propagating error.
                unsafe { sift_host_free(bytes.cast_mut().cast()) };
                return Err(e);
            }
        };
        sh.doc.pay = q.cast();
        sh.doc.paycap = cap;
    }
    if len >= PAY_STANDALONE_MIN {
        let copy = match alloc_in(sh.mcxt, len as usize, false) {
            Ok(p) => p.cast::<c_char>(),
            Err(e) => {
                // SAFETY: free serialized bytes before propagating error.
                unsafe { sift_host_free(bytes.cast_mut().cast()) };
                return Err(e);
            }
        };
        // SAFETY: `copy` and `bytes` are disjoint buffers of `len` bytes.
        unsafe {
            ptr::copy_nonoverlapping(bytes, copy, len as usize);
            sift_host_free(bytes.cast_mut().cast());
            let idx = sh.doc.npay as usize;
            ptr::write(
                sh.doc.pay.add(idx),
                CSiftShredPay {
                    key,
                    slot,
                    off: 0,
                    len,
                    tag,
                    hslot: 0,
                    ptr: copy,
                },
            );
            sh.doc.npay += 1;
            sh.doc.pay_own_bytes += u64::from(len);
        }
    } else {
        let need_text = (sh.doc.npaytext as usize) + (len as usize);
        if need_text > sh.doc.paytextcap as usize {
            let mut cap = sh.doc.paytextcap;
            let q = match pay_grow(sh, sh.doc.paytext.cast(), &mut cap, 256, need_text, 1) {
                Ok(q) => q,
                Err(e) => {
                    // SAFETY: free serialized bytes before propagating error.
                    unsafe { sift_host_free(bytes.cast_mut().cast()) };
                    return Err(e);
                }
            };
            sh.doc.paytext = q.cast();
            sh.doc.paytextcap = cap;
        }
        // SAFETY: `paytext + npaytext` holds at least `len` writable bytes.
        unsafe {
            if len > 0 {
                ptr::copy_nonoverlapping(
                    bytes,
                    sh.doc.paytext.add(sh.doc.npaytext as usize),
                    len as usize,
                );
            }
            sift_host_free(bytes.cast_mut().cast());
            let idx = sh.doc.npay as usize;
            ptr::write(
                sh.doc.pay.add(idx),
                CSiftShredPay {
                    key,
                    slot,
                    off: sh.doc.npaytext,
                    len,
                    tag,
                    hslot: 0,
                    ptr: ptr::null(),
                },
            );
            sh.doc.npay += 1;
            sh.doc.npaytext += len;
        }
    }
    // SAFETY: `sh.doc.pay` has `sh.doc.npay` valid entries.
    unsafe {
        if sh.doc.pay_ht.is_null() {
            if sh.doc.npay > PAY_HT_MIN_PAYLOADS {
                pay_ht_grow(sh)?;
            }
        } else if sh.doc.npay.saturating_mul(2) > sh.doc.pay_ht_cap {
            pay_ht_grow(sh)?;
        } else {
            let last = sh.doc.npay - 1;
            pay_ht_insert(&mut sh.doc, last);
        }
    }
    Ok(())
}
