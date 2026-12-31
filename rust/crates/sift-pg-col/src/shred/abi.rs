//! Live C-ABI cutover for `src/col/shred/shred.c` (`sift_shred_*` state machine).
//!
//! Compiled under both `host-pg` and `host-embed`. On PostgreSQL, fallible entry
//! points are invoked through thin `SIFT_RS_CALL` trampolines so `ereport(ERROR)` never unwinds across Rust.
pub use sift_shred::shred_abi_consts::*;

use crate::host::table::{sift_cdict_create, sift_cdict_find, sift_rs_cdict_intern};
use crate::host::types::{CSiftShredNode, CSiftShredSpec, SiftCDictC};
use crate::views::{ShredNodeView, ShredSpecView};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::ManuallyDrop;
use core::ops::{Deref, DerefMut};
use core::ptr::{self, NonNull};
use core::sync::atomic::AtomicBool;
use sift_abi::col::{SIFT_COLTAG_NONE, SIFT_COLTAG_UNKNOWN};
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{copy_opt, err_from_buf, opt_slice, opt_slice_mut};
use sift_pg_core::c::{sift_host_alloc, sift_host_free, sift_host_realloc};
use sift_shred::hash::sift_fib64;

pub use crate::abi::consts::{SIFT_SHRED_OVERFLOW, SIFT_SHRED_VALUE};

/// Testing GUC variable previously defined in `src/col/shred/shred.c`.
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
        f.debug_struct("CSiftShredVal").field("bits", &unsafe { self.i }).finish()
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredCol {
    state: *mut u8,
    val: *mut CSiftShredVal,
    tag: *mut u8,
    ovf: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredGroup {
    n: u32,
    pn: u32,
    end: *mut u32,
    lstate: *mut u8,
    ltag: *mut u8,
    keyid: *mut u32,
    cap: u32,
    pcap: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredPay {
    pub key: i32,
    pub slot: u32,
    off: u32,
    len: u32,
    tag: u8,
    hslot: u32,
    ptr: *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShredDoc {
    col: *mut CSiftShredCol,
    grp: *mut CSiftShredGroup,
    text: *mut c_char,
    pub(super) ntext: u32,
    textcap: u32,
    pub(super) nelems: u32,
    pay: *mut CSiftShredPay,
    npay: u32,
    paycap: u32,
    pay_ht: *mut u32,
    pay_ht_cap: u32,
    paytext: *mut c_char,
    npaytext: u32,
    paytextcap: u32,
    pay_own_bytes: u64,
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
    pub(super) node: *const CSiftShredNode,
    pub(super) pending: *const CSiftShredNode,
    pub(super) keyid: u32,
    pub(super) matched: u32,
    pub(super) truncated: bool,
    pub(super) ev: *const c_void,
    pub(super) evtag: u8,
}

impl CSiftShredFrame {
    #[inline]
    pub(super) fn node_view(&self) -> Option<ShredNodeView<'_>> {
        // SAFETY: every frame node pointer comes from the shredder's live `spec`.
        unsafe { ShredNodeView::from_raw(self.node) }
    }
}

pub type PayFn = unsafe extern "C" fn(ev: *const c_void, len: *mut u32) -> *const c_char;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftShred {
    spec: *const CSiftShredSpec,
    pub(super) doc: CSiftShredDoc,
    dict: *mut SiftCDictC,
    pub(super) limits: CSiftShredLimits,
    mcxt: *mut HostMemCtx,
    dict_cx: *mut HostMemCtx,
    frames: *mut CSiftShredFrame,
    nframes: c_int,
    maxframes: c_int,
    pub(super) root_done: bool,
    pub(super) docdepth: c_int,
    pub(super) any_length: bool,
    pub(super) evtag: u8,
    pub(super) ev: *const c_void,
    pub(super) pay_fn: Option<PayFn>,
}

const _: () = assert!(core::mem::size_of::<CSiftShredVal>() == 8);
const _: () = assert!(core::mem::size_of::<CSiftShredCol>() == 32);
const _: () = assert!(core::mem::size_of::<CSiftShredGroup>() == 48);
const _: () = assert!(core::mem::size_of::<CSiftShredPay>() == 32);
const _: () = assert!(core::mem::size_of::<CSiftShredDoc>() == 96);
const _: () = assert!(core::mem::size_of::<CSiftShredLimits>() == 12);
const _: () = assert!(core::mem::size_of::<CSiftShredFrame>() == 48);
const _: () = assert!(core::mem::size_of::<CSiftShred>() == 192);

#[derive(Copy, Clone, Debug)]
pub struct ShredGroupView<'a> {
    pub n: u32,
    pub ends: &'a [u32],
    pub lstate: &'a [u8],
    pub ltag: &'a [u8],
    pub keyids: &'a [u32],
}

#[derive(Copy, Clone, Debug)]
pub struct ShredColView<'a> {
    pub state: &'a [u8],
    pub tag: &'a [u8],
    pub val: &'a [CSiftShredVal],
    pub ovf: u32,
}

/// RAII owner of a [`CSiftShred`] allocated inside its own `MemoryContext`.
#[derive(Debug)]
pub struct OwnedShred(NonNull<CSiftShred>);

impl OwnedShred {
    #[inline]
    pub fn into_raw(self) -> *mut CSiftShred {
        ManuallyDrop::new(self).0.as_ptr()
    }
}

impl Deref for OwnedShred {
    type Target = CSiftShred;
    #[inline]
    fn deref(&self) -> &CSiftShred {
        // SAFETY: `self.0` was allocated in `mcxt` and stays valid until `Drop`.
        unsafe { self.0.as_ref() }
    }
}

impl DerefMut for OwnedShred {
    #[inline]
    fn deref_mut(&mut self) -> &mut CSiftShred {
        // SAFETY: `self` has exclusive ownership of `self.0`.
        unsafe { self.0.as_mut() }
    }
}

impl Drop for OwnedShred {
    fn drop(&mut self) {
        // SAFETY: `self.0` owns `self.mcxt`, which also holds `self.0` itself.
        ctx_delete(unsafe { self.0.as_ref().mcxt });
    }
}

#[cfg(feature = "host-pg")]
use crate::shred::host::{
    sift_r3_shred_call_pay_fn, sift_r3_shred_ctx_create, sift_r3_shred_ctx_delete, sift_r3_shred_limit,
};

#[cfg(not(feature = "host-pg"))]
unsafe extern "C" {
    fn AllocSetContextCreate(
        parent: *mut HostMemCtx,
        name: *const c_char,
        min: usize,
        init: usize,
        max: usize,
    ) -> *mut HostMemCtx;
}

pub const fn is_numeric(ty: c_int) -> bool {
    ty >= SIFT_SHRED_INT2 && ty <= SIFT_SHRED_FLOAT8
}
pub const fn is_textual(ty: c_int) -> bool {
    ty == SIFT_SHRED_TEXT || ty == SIFT_SHRED_ASTEXT
}
fn host_alloc_or_grow(mcxt: *mut HostMemCtx, p: *mut u8, size: usize, zero: bool) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::default();
    // SAFETY: allocates in `mcxt` or reallocates `p` with host error capture in `eb`.
    let q = unsafe {
        if p.is_null() {
            sift_host_alloc(mcxt, ptr::null_mut(), size.max(1), 8, zero, &mut eb)
        } else {
            sift_host_realloc(p, ptr::null_mut(), size.max(1), &mut eb)
        }
    };
    if q.is_null() { Err(err_from_buf(SiftStatus::from_u32(eb.status), &eb)) } else { Ok(q) }
}
fn alloc_in(cx: *mut HostMemCtx, bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    host_alloc_or_grow(cx, ptr::null_mut(), bytes, zero)
}
fn regrow(mcxt: *mut HostMemCtx, p: *mut u8, size: usize) -> Result<*mut u8, SiftError> {
    host_alloc_or_grow(mcxt, p, size, false)
}

fn ctx_create(parent: *mut HostMemCtx, name: &CStr, cached: bool, small: bool) -> Result<*mut HostMemCtx, SiftError> {
    #[cfg(feature = "host-pg")]
    // SAFETY: `parent` is null or a valid `MemoryContext`; `name` is a valid C string.
    {
        unsafe { sift_r3_shred_ctx_create(parent, name.as_ptr(), cached, small) }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (cached, small);
        // SAFETY: `AllocSetContextCreate` is provided by `sqlite/host/host.c`.
        let out = unsafe { AllocSetContextCreate(parent, name.as_ptr(), 0, 0, 0) };
        if out.is_null() {
            Err(SiftError::oom("out of memory creating shredder context", String::new()))
        } else {
            Ok(out)
        }
    }
}

pub(super) fn ctx_delete(cx: *mut HostMemCtx) {
    if cx.is_null() {
        return;
    }
    #[cfg(feature = "host-pg")]
    // SAFETY: `cx` was created by `sift_r3_shred_ctx_create`.
    unsafe {
        sift_r3_shred_ctx_delete(cx)
    };
    #[cfg(not(feature = "host-pg"))]
    // SAFETY: `cx` was created by `AllocSetContextCreate`.
    unsafe {
        crate::abi::externs::MemoryContextDelete(cx.cast())
    };
}

fn call_pay_fn(pay_fn: PayFn, ev: *const c_void) -> Result<(*const c_char, u32), SiftError> {
    #[cfg(feature = "host-pg")]
    // SAFETY: `pay_fn` and `ev` were paired by `enable_jsonb_payloads` / `with_event`.
    {
        unsafe { sift_r3_shred_call_pay_fn(pay_fn, ev) }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let mut len = 0u32;
        // SAFETY: embedded caller guarantees `pay_fn` is callable with `ev`.
        Ok((unsafe { pay_fn(ev, &mut len) }, len))
    }
}

fn shred_limit_u32(which: c_int, def: u32) -> u32 {
    #[cfg(feature = "host-pg")]
    // SAFETY: reads `sift.test_limits` for shredder limits.
    {
        unsafe { sift_r3_shred_limit(which, def) }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = which;
        def
    }
}

fn grown_cap(cur: u32, need: u32) -> u32 {
    let base = 16u64.max(u64::from(cur) * 2);
    let need = u64::from(need);
    let cap = if need <= base { base } else { base.saturating_mul(need.div_ceil(base).next_power_of_two()) };
    cap.min(u64::from(u32::MAX)) as u32
}

fn pay_hash(key: i32, slot: u32) -> u32 {
    (sift_fib64((u64::from(key as u32) << 32) | u64::from(slot)) >> 32) as u32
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
    mcxt: *mut HostMemCtx,
    p: *mut u8,
    cap: &mut u32,
    min: usize,
    need: usize,
    w: usize,
) -> Result<*mut u8, SiftError> {
    let limit = PG_MAX_ALLOC_SIZE / w;
    if need > limit {
        return Err(pay_limit_err());
    }
    let grown = min.max((*cap as usize) * 2).max(need).min(limit);
    let q = regrow(mcxt, p, grown * w)?;
    *cap = grown as u32;
    Ok(q)
}

fn release_buf<T>(buf: &mut *mut T, cap: &mut u32, retain: u32) {
    if *cap <= retain {
        return;
    }
    if !buf.is_null() {
        // SAFETY: buffer was allocated in `mcxt` via `sift_host_alloc`/`realloc`.
        unsafe { sift_host_free(*buf) };
    }
    *buf = ptr::null_mut();
    *cap = 0;
}

impl CSiftShredDoc {
    pub fn find_pay(&self, key: i32, slot: u32) -> Option<(&[u8], u8)> {
        // SAFETY: `pay`, `pay_ht`, and `paytext` are maintained exclusively by `CSiftShred`.
        unsafe {
            let pays = opt_slice(self.pay, self.npay as usize);
            let mut found = self.npay;
            if !self.pay_ht.is_null() {
                let ht = opt_slice(self.pay_ht, self.pay_ht_cap as usize);
                let mask = self.pay_ht_cap - 1;
                let mut at = pay_hash(key, slot) & mask;
                while ht[at as usize] != 0 {
                    let idx = ht[at as usize] - 1;
                    let p = &pays[idx as usize];
                    if p.key == key && p.slot == slot {
                        found = idx;
                        break;
                    }
                    at = (at + 1) & mask;
                }
            } else if let Some((i, _)) = pays.iter().enumerate().rev().find(|(_, p)| p.key == key && p.slot == slot) {
                found = i as u32;
            }
            let p = pays.get(found as usize)?;
            let bytes = if !p.ptr.is_null() {
                opt_slice(p.ptr.cast::<u8>(), p.len as usize)
            } else {
                opt_slice(self.paytext.cast::<u8>(), self.npaytext as usize)
                    .get(p.off as usize..p.off as usize + p.len as usize)?
            };
            Some((bytes, p.tag))
        }
    }

    pub fn expand_parents(&self, g: usize, parent: &mut [u32]) {
        // SAFETY: `self.grp` and `gr.end` cover `g + 1` groups and `gr.pn` parent ranges.
        let ends = unsafe {
            let Some(gr) = opt_slice(self.grp, g + 1).get(g) else {
                return;
            };
            opt_slice(gr.end, gr.pn as usize)
        };
        let mut from = 0usize;
        for (p, &end) in ends.iter().enumerate() {
            let to = (end as usize).min(parent.len());
            if from < to {
                parent[from..to].fill(p as u32);
            }
            from = to;
        }
    }

    pub(super) unsafe fn expand_parents_raw(&self, g: c_int, parent: *mut u32) {
        if g < 0 || parent.is_null() {
            return;
        }
        // SAFETY: C caller guarantees `g < ngroups` and `parent` has room for `grp[g].n` entries.
        unsafe {
            let gu = g as usize;
            let Some(gr) = opt_slice(self.grp, gu + 1).get(gu) else {
                return;
            };
            let ends = opt_slice(gr.end, gr.pn as usize);
            let rows = ends.last().map_or(0, |&end| end as usize);
            self.expand_parents(gu, opt_slice_mut(parent, rows));
        }
    }

    fn pay_ht_insert(&mut self, idx: u32) {
        // SAFETY: `pay_ht` is a power-of-two array of `pay_ht_cap` entries; `idx < npay`.
        unsafe {
            let pays = opt_slice_mut(self.pay, self.npay as usize);
            let ht = opt_slice_mut(self.pay_ht, self.pay_ht_cap as usize);
            let (pkey, pslot) = (pays[idx as usize].key, pays[idx as usize].slot);
            let mask = self.pay_ht_cap - 1;
            let mut at = pay_hash(pkey, pslot) & mask;
            while ht[at as usize] != 0 {
                let q = &pays[(ht[at as usize] - 1) as usize];
                if q.key == pkey && q.slot == pslot {
                    break;
                }
                at = (at + 1) & mask;
            }
            ht[at as usize] = idx + 1;
            pays[idx as usize].hslot = at;
        }
    }

    fn pay_ht_reset(&mut self) {
        if self.pay_ht.is_null() {
            return;
        }
        // SAFETY: `pay_ht` was allocated via `regrow` and `pay[i].hslot < pay_ht_cap`.
        unsafe {
            if self.pay_ht_cap > SIFT_SHRED_RETAIN {
                sift_host_free(self.pay_ht);
                (self.pay_ht, self.pay_ht_cap) = (ptr::null_mut(), 0);
            } else {
                let ht = opt_slice_mut(self.pay_ht, self.pay_ht_cap as usize);
                for p in opt_slice(self.pay, self.npay as usize) {
                    ht[p.hslot as usize] = 0;
                }
            }
        }
    }
}

impl CSiftShred {
    /// # Safety
    /// `spec` must be non-null and remain valid and immutable for the lifetime of the shredder.
    pub unsafe fn create(
        spec: *const CSiftShredSpec,
        limits: Option<&CSiftShredLimits>,
        cached: bool,
    ) -> Result<OwnedShred, SiftError> {
        if spec.is_null() {
            return Err(SiftError::invalid("null shred spec"));
        }
        let cx = ctx_create(ptr::null_mut(), if cached { c"sift cache shred" } else { c"sift shred" }, cached, false)?;
        let res = (|| -> Result<OwnedShred, SiftError> {
            let sh_ptr = alloc_in(cx, core::mem::size_of::<CSiftShred>(), true)?.cast::<CSiftShred>();
            // SAFETY: `sh_ptr` is freshly zero-allocated in `cx`; `spec` is valid by caller contract.
            unsafe {
                let sh = &mut *sh_ptr;
                sh.mcxt = cx;
                sh.spec = spec;
                sh.limits.max_elems = limits
                    .and_then(|l| (l.max_elems != 0).then_some(l.max_elems))
                    .unwrap_or_else(|| shred_limit_u32(0, SIFT_SHRED_DEFAULT_ELEMS));
                sh.limits.max_bytes =
                    limits.and_then(|l| (l.max_bytes != 0).then_some(l.max_bytes)).unwrap_or(SIFT_SHRED_DEFAULT_BYTES);
                sh.limits.max_keys = limits
                    .and_then(|l| (l.max_keys != 0).then_some(l.max_keys))
                    .unwrap_or_else(|| shred_limit_u32(1, SIFT_SHRED_DEFAULT_KEYS));
                let sp = &*spec;
                sh.doc.col =
                    alloc_in(cx, sp.ncols.max(0) as usize * core::mem::size_of::<CSiftShredCol>(), true)?.cast();
                sh.doc.grp =
                    alloc_in(cx, sp.ngroups.max(0) as usize * core::mem::size_of::<CSiftShredGroup>(), true)?.cast();
                sh.frames = alloc_in(cx, MAX_FRAMES * core::mem::size_of::<CSiftShredFrame>(), false)?.cast();
                sh.maxframes = MAX_FRAMES as i32;
            }
            NonNull::new(sh_ptr).map(OwnedShred).ok_or_else(|| SiftError::invariant("null shredder allocation"))
        })();
        if res.is_err() {
            ctx_delete(cx);
        }
        res
    }

    pub fn spec(&self) -> ShredSpecView<'_> {
        // SAFETY: `self.spec` stays valid for the lifetime of `self`.
        unsafe { ShredSpecView::from_ref(&*self.spec) }
    }
    pub const fn doc(&self) -> &CSiftShredDoc {
        &self.doc
    }
    pub const fn mcxt_ptr(&self) -> *mut HostMemCtx {
        self.mcxt
    }
    pub(super) fn free_mcxt(&self) {
        ctx_delete(self.mcxt);
    }
    pub fn reset_keys(&mut self) {
        if !self.dict_cx.is_null() {
            ctx_delete(self.dict_cx);
            (self.dict_cx, self.dict) = (ptr::null_mut(), ptr::null_mut());
        }
    }
    pub fn text_bytes(&self) -> &[u8] {
        // SAFETY: `self.doc.text` has `self.doc.ntext` initialized bytes.
        unsafe { opt_slice(self.doc.text.cast::<u8>(), self.doc.ntext as usize) }
    }
    pub fn text_slice(&self, s: CSiftShredStr) -> &[u8] {
        self.text_bytes().get(s.off as usize..s.off as usize + s.len as usize).unwrap_or(&[])
    }

    pub fn group(&self, grp: usize) -> ShredGroupView<'_> {
        // SAFETY: `self.doc.grp` has `ngroups` entries and each buffer matches `n`/`pn`.
        unsafe {
            let Some(g) = opt_slice(self.doc.grp, self.spec().groups.len()).get(grp) else {
                return ShredGroupView { n: 0, ends: &[], lstate: &[], ltag: &[], keyids: &[] };
            };
            ShredGroupView {
                n: g.n,
                ends: opt_slice(g.end, g.pn as usize),
                lstate: opt_slice(g.lstate, g.pn as usize),
                ltag: opt_slice(g.ltag, g.pn as usize),
                keyids: opt_slice(g.keyid, g.n as usize),
            }
        }
    }

    pub fn col(&self, col: usize, n: usize) -> ShredColView<'_> {
        // SAFETY: `self.doc.col` has `ncols` entries and buffers have at least `n` slots.
        unsafe {
            let Some(c) = opt_slice(self.doc.col, self.spec().cols.len()).get(col) else {
                return ShredColView { state: &[], tag: &[], val: &[], ovf: 0 };
            };
            ShredColView {
                state: opt_slice(c.state, n),
                tag: opt_slice(c.tag, n),
                val: opt_slice(c.val, n),
                ovf: c.ovf,
            }
        }
    }

    #[inline]
    pub fn doc_pays(&self) -> &[CSiftShredPay] {
        // SAFETY: `self.doc.pay` has `self.doc.npay` entries.
        unsafe { opt_slice(self.doc.pay, self.doc.npay as usize) }
    }

    pub fn dict_key(&self, id: u32) -> Option<&[u8]> {
        if id == SIFT_SHRED_NO_KEY || self.dict.is_null() {
            return None;
        }
        let mut len = 0u32;
        // SAFETY: `self.dict` is a live `SiftCDict` owned by `self.dict_cx`.
        unsafe {
            let ptr = crate::host::table::sift_cdict_str(self.dict, id, &mut len);
            (!ptr.is_null()).then(|| opt_slice(ptr.cast::<u8>(), len as usize))
        }
    }

    pub fn reset_doc(&mut self) -> Result<(), SiftError> {
        let (ngroups, ncols) = {
            let sp = self.spec();
            (sp.groups.len(), sp.cols.len())
        };
        // SAFETY: frees standalone pay buffers before resetting pay_ht and large buffers.
        unsafe {
            for pay in opt_slice(self.doc.pay, self.doc.npay as usize) {
                if !pay.ptr.is_null() {
                    sift_host_free(pay.ptr.cast_mut());
                }
            }
        }
        self.doc.pay_ht_reset();
        self.release_large();
        // SAFETY: `self.doc.grp` has `ngroups` entries and `self.doc.col` has `ncols` entries.
        unsafe {
            for gr in opt_slice_mut(self.doc.grp, ngroups) {
                (gr.n, gr.pn) = (0, 0);
            }
            for col in opt_slice_mut(self.doc.col, ncols) {
                col.ovf = 0;
            }
        }
        (self.doc.ntext, self.doc.nelems, self.doc.npay, self.doc.npaytext, self.doc.pay_own_bytes) = (0, 0, 0, 0, 0);
        (self.ev, self.nframes, self.root_done, self.docdepth) = (ptr::null(), 0, false, 0);
        self.open_element(0, 0)
    }

    pub(super) const fn frames_slice_len_is_docdepth(&self) -> bool {
        self.nframes == self.docdepth
    }

    pub(super) fn frames_slice(&self) -> &[CSiftShredFrame] {
        // SAFETY: `self.frames` has `nframes` active frames.
        unsafe { opt_slice(self.frames, self.nframes.max(0) as usize) }
    }

    #[inline]
    pub(super) fn frames_slice_mut(&mut self) -> &mut [CSiftShredFrame] {
        // SAFETY: `self.frames` has `nframes` active frames.
        unsafe { opt_slice_mut(self.frames, self.nframes.max(0) as usize) }
    }

    #[inline]
    pub(super) fn push_frame_node(&mut self, node: *const CSiftShredNode) -> Result<(), SiftError> {
        if self.nframes == self.maxframes {
            return Err(SiftError::invariant("sift shred: nesting deeper than the spec allows"));
        }
        let idx = self.nframes as usize;
        self.nframes += 1;
        self.frames_slice_mut()[idx] = CSiftShredFrame {
            node,
            pending: ptr::null(),
            keyid: 0,
            matched: 0,
            truncated: false,
            ev: self.ev,
            evtag: self.evtag,
        };
        Ok(())
    }

    pub(super) fn pop_frame_and_close(&mut self) {
        if self.nframes <= 0 {
            return;
        }
        self.nframes -= 1;
        let idx = self.nframes as usize;
        let ngroups = self.spec().groups.len();
        // SAFETY: `idx < maxframes`, `node` comes from `self.spec`, and `gr.end` has `gr.pcap >= p + 1`.
        unsafe {
            let node = &*opt_slice(self.frames, idx + 1)[idx].node;
            if node.kind != N_OBJ {
                let grps = opt_slice_mut(self.doc.grp, ngroups);
                if let Some(pg) = grps.get(node.pgroup as usize) {
                    let p = (pg.n - 1) as usize;
                    if let Some(gr) = grps.get_mut(node.group as usize)
                        && let Some(end_slot) = opt_slice_mut(gr.end, p + 1).get_mut(p)
                    {
                        *end_slot = gr.n;
                    }
                }
            }
        }
    }

    pub(super) fn set_leaf_slot(
        &mut self,
        group: usize,
        col: usize,
        val: Option<CSiftShredVal>,
        st: u8,
        reason: u32,
        tag: u8,
    ) {
        let (ncols, ngroups) = {
            let sp = self.spec();
            (sp.cols.len(), sp.groups.len())
        };
        // SAFETY: `col < ncols`, `group < ngroups`, and `gr.n >= 1` after `open_element`.
        unsafe {
            let cols = opt_slice_mut(self.doc.col, ncols);
            let grps = opt_slice(self.doc.grp, ngroups);
            let c = &mut cols[col];
            let i = (grps[group].n - 1) as usize;
            if let Some(v) = val {
                opt_slice_mut(c.val, i + 1)[i] = v;
            }
            opt_slice_mut(c.state, i + 1)[i] = st;
            opt_slice_mut(c.tag, i + 1)[i] = tag;
            c.ovf |= reason;
        }
    }

    pub(super) fn set_list_slot(&mut self, pgroup: usize, group: usize, st: u8, tag: u8) -> u32 {
        let ngroups = self.spec().groups.len();
        // SAFETY: `pgroup < ngroups`, `group < ngroups`, and `gr.pcap >= p + 1`.
        unsafe {
            let grps = opt_slice_mut(self.doc.grp, ngroups);
            let p = grps[pgroup].n - 1;
            let pu = p as usize;
            let gr = &mut grps[group];
            opt_slice_mut(gr.lstate, pu + 1)[pu] = st;
            opt_slice_mut(gr.ltag, pu + 1)[pu] = tag;
            p
        }
    }

    pub(super) fn col_ovf_or(&mut self, col: usize, reason: u32) {
        let ncols = self.spec().cols.len();
        // SAFETY: `col < ncols` from `self.spec`.
        unsafe { opt_slice_mut(self.doc.col, ncols)[col].ovf |= reason };
    }

    pub(super) fn append_text(&mut self, bytes: &[u8]) -> Result<CSiftShredStr, SiftError> {
        let ulen = bytes.len() as u32;
        let need = u64::from(self.doc.ntext) + u64::from(ulen);
        if self.doc.text.is_null() || need > u64::from(self.doc.textcap) {
            let cap =
                4096u64.max(u64::from(self.doc.textcap) * 2).min(u64::from(self.limits.max_bytes)).max(need) as u32;
            self.doc.text = regrow(self.mcxt, self.doc.text.cast(), cap as usize)?.cast();
            self.doc.textcap = cap;
        }
        let off = self.doc.ntext;
        if ulen > 0 {
            // SAFETY: `self.doc.text` has capacity `self.doc.textcap >= off + ulen`.
            let dst = unsafe { opt_slice_mut(self.doc.text.cast::<u8>(), self.doc.textcap as usize) };
            dst[off as usize..off as usize + bytes.len()].copy_from_slice(bytes);
        }
        self.doc.ntext += ulen;
        Ok(CSiftShredStr { off, len: ulen })
    }

    pub(super) fn intern_key(&mut self, key: &[u8]) -> Result<u32, SiftError> {
        if self.dict_cx.is_null() {
            self.dict_cx = ctx_create(self.mcxt, c"sift shred keys", false, true)?;
        }
        let len = key.len() as u32;
        let max_kb = shred_limit_u32(2, SIFT_SHRED_MAX_KEY_BYTES as u32);
        let mut eb = SiftErrBuf::default();
        // SAFETY: `dict_cx` is valid; `dict` is initialized if null; `key` is readable for `len` bytes.
        let code = unsafe {
            if self.dict.is_null() {
                self.dict = sift_cdict_create(self.dict_cx);
            }
            let id = sift_cdict_find(self.dict, key.as_ptr().cast(), len);
            if id >= 0 {
                return Ok(id as u32);
            }
            if (*self.dict).n >= self.limits.max_keys || len > max_kb {
                return Ok(SIFT_SHRED_NO_KEY);
            }
            sift_rs_cdict_intern(self.dict, key.as_ptr().cast(), len, &mut eb)
        };
        if !SiftStatus::from_u32(eb.status).is_ok() {
            return Err(err_from_buf(SiftStatus::from_u32(eb.status), &eb));
        }
        Ok(code)
    }

    fn reserve_elems(&mut self, g: usize, need: u32) -> Result<(), SiftError> {
        let spec_ptr = self.spec;
        // SAFETY: `spec_ptr` is immutable for the lifetime of `self`; `g < ngroups`.
        unsafe {
            let sp = ShredSpecView::from_ref(&*spec_ptr);
            let gr_cap = opt_slice(self.doc.grp, sp.groups.len())[g].cap;
            if need <= gr_cap {
                return Ok(());
            }
            let cap = grown_cap(gr_cap, need);
            let cap_sz = cap as usize;
            let doc_cols = opt_slice_mut(self.doc.col, sp.cols.len());
            for &ci in sp.group_cols(g) {
                let col = &mut doc_cols[ci as usize];
                col.state = regrow(self.mcxt, col.state.cast(), cap_sz)?.cast();
                col.tag = regrow(self.mcxt, col.tag.cast(), cap_sz)?.cast();
                col.val = regrow(self.mcxt, col.val.cast(), cap_sz * core::mem::size_of::<CSiftShredVal>())?.cast();
            }
            let gr = &mut opt_slice_mut(self.doc.grp, sp.groups.len())[g];
            if sp.groups[g].kind == SIFT_SHRED_MAP {
                gr.keyid = regrow(self.mcxt, gr.keyid.cast(), cap_sz * core::mem::size_of::<u32>())?.cast();
            }
            gr.cap = cap;
        }
        Ok(())
    }

    fn reserve_parents(&mut self, g: usize, need: u32) -> Result<(), SiftError> {
        let ngroups = self.spec().groups.len();
        // SAFETY: `g < ngroups`.
        unsafe {
            let gr = &mut opt_slice_mut(self.doc.grp, ngroups)[g];
            if need <= gr.pcap {
                return Ok(());
            }
            let cap = grown_cap(gr.pcap, need);
            let cap_sz = cap as usize;
            gr.end = regrow(self.mcxt, gr.end.cast(), cap_sz * core::mem::size_of::<u32>())?.cast();
            gr.lstate = regrow(self.mcxt, gr.lstate.cast(), cap_sz)?.cast();
            gr.ltag = regrow(self.mcxt, gr.ltag.cast(), cap_sz)?.cast();
            gr.pcap = cap;
        }
        Ok(())
    }

    pub(super) fn open_element(&mut self, g: usize, keyid: u32) -> Result<(), SiftError> {
        let spec_ptr = self.spec;
        // SAFETY: `spec_ptr` is immutable for the lifetime of `self`; `g < ngroups`.
        unsafe {
            let sp = ShredSpecView::from_ref(&*spec_ptr);
            let (ngroups, ncols) = (sp.groups.len(), sp.cols.len());
            let i = opt_slice(self.doc.grp, ngroups)[g].n;
            self.reserve_elems(g, i + 1)?;
            let idx = i as usize;
            let cols = opt_slice_mut(self.doc.col, ncols);
            for &ci in sp.group_cols(g) {
                let col = &mut cols[ci as usize];
                opt_slice_mut(col.state, idx + 1)[idx] = SIFT_SHRED_ABSENT;
                opt_slice_mut(col.tag, idx + 1)[idx] = SIFT_COLTAG_UNKNOWN;
                opt_slice_mut(col.val, idx + 1)[idx].i = 0;
            }
            let gr = &mut opt_slice_mut(self.doc.grp, ngroups)[g];
            if sp.groups[g].kind == SIFT_SHRED_MAP {
                opt_slice_mut(gr.keyid, idx + 1)[idx] = keyid;
            }
            gr.n = i + 1;
            for &ch_i32 in sp.group_children(g) {
                let ch_idx = ch_i32 as usize;
                self.reserve_parents(ch_idx, i + 1)?;
                let ch = &mut opt_slice_mut(self.doc.grp, ngroups)[ch_idx];
                opt_slice_mut(ch.end, idx + 1)[idx] = ch.n;
                opt_slice_mut(ch.lstate, idx + 1)[idx] = SIFT_SHRED_ABSENT;
                opt_slice_mut(ch.ltag, idx + 1)[idx] = SIFT_COLTAG_UNKNOWN;
                ch.pn = i + 1;
            }
        }
        Ok(())
    }

    fn release_large(&mut self) {
        let spec_ptr = self.spec;
        // SAFETY: `spec_ptr` is immutable; `self.doc` buffers were allocated in `self.mcxt`.
        unsafe {
            let sp = ShredSpecView::from_ref(&*spec_ptr);
            let doc_grps = opt_slice_mut(self.doc.grp, sp.groups.len());
            let doc_cols = opt_slice_mut(self.doc.col, sp.cols.len());
            for (g, gr) in doc_grps.iter_mut().enumerate() {
                if gr.cap > SIFT_SHRED_RETAIN {
                    for &ci in sp.group_cols(g) {
                        let col = &mut doc_cols[ci as usize];
                        sift_host_free(col.state);
                        sift_host_free(col.tag);
                        sift_host_free(col.val);
                        (col.state, col.tag, col.val) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
                    }
                    if !gr.keyid.is_null() {
                        sift_host_free(gr.keyid);
                    }
                    (gr.keyid, gr.cap) = (ptr::null_mut(), 0);
                }
                if gr.pcap > SIFT_SHRED_RETAIN {
                    sift_host_free(gr.end);
                    sift_host_free(gr.lstate);
                    sift_host_free(gr.ltag);
                    (gr.end, gr.lstate, gr.ltag, gr.pcap) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0);
                }
            }
        }
        release_buf(&mut self.doc.text, &mut self.doc.textcap, SIFT_SHRED_RETAIN * 16);
        release_buf(&mut self.doc.pay, &mut self.doc.paycap, SIFT_SHRED_RETAIN);
        release_buf(&mut self.doc.paytext, &mut self.doc.paytextcap, SIFT_SHRED_RETAIN * 16);
    }

    fn pay_ht_grow(&mut self) -> Result<(), SiftError> {
        let base = 64u32.max(self.doc.pay_ht_cap);
        let need = self.doc.npay.saturating_mul(2);
        let cap = if need <= base { base } else { base.saturating_mul(need.div_ceil(base).next_power_of_two()) };
        let new_ht =
            regrow(self.mcxt, self.doc.pay_ht.cast(), cap as usize * core::mem::size_of::<u32>())?.cast::<u32>();
        // SAFETY: `new_ht` has `cap` writable `u32` slots.
        unsafe { opt_slice_mut(new_ht, cap as usize).fill(0) };
        (self.doc.pay_ht, self.doc.pay_ht_cap) = (new_ht, cap);
        for i in 0..self.doc.npay {
            self.doc.pay_ht_insert(i);
        }
        Ok(())
    }

    pub(super) fn pay_keep_ev(&mut self, ev: *const c_void, key: i32, slot: u32, tag: u8) -> Result<(), SiftError> {
        let Some(pay_fn) = self.pay_fn else { return Ok(()) };
        if ev.is_null() || tag == SIFT_COLTAG_UNKNOWN || tag == SIFT_COLTAG_NONE {
            return Ok(());
        }
        let (bytes, len) = call_pay_fn(pay_fn, ev)?;
        struct FreeBytes(*const c_char);
        impl Drop for FreeBytes {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: `pay_fn` returns a `palloc`'d buffer owned by the shredder.
                    unsafe { sift_host_free(self.0.cast_mut()) };
                }
            }
        }
        let _free_bytes = FreeBytes(bytes);

        let total = (self.doc.npaytext as u64).saturating_add(self.doc.pay_own_bytes).saturating_add(u64::from(len));
        if total > PG_MAX_ALLOC_SIZE as u64 {
            return Err(pay_limit_err());
        }
        if self.doc.npay == self.doc.paycap {
            let mut cap = self.doc.paycap;
            let q = pay_grow(
                self.mcxt,
                self.doc.pay.cast(),
                &mut cap,
                16,
                self.doc.npay as usize + 1,
                core::mem::size_of::<CSiftShredPay>(),
            )?;
            (self.doc.pay, self.doc.paycap) = (q.cast(), cap);
        }
        if len >= PAY_STANDALONE_MIN {
            let copy = alloc_in(self.mcxt, len as usize, false)?.cast::<c_char>();
            // SAFETY: `bytes` and `copy` are non-overlapping buffers of `len` bytes.
            unsafe {
                copy_opt(bytes, copy, len as usize);
                opt_slice_mut(self.doc.pay, self.doc.paycap as usize)[self.doc.npay as usize] =
                    CSiftShredPay { key, slot, off: 0, len, tag, hslot: 0, ptr: copy };
            }
            self.doc.npay += 1;
            self.doc.pay_own_bytes += u64::from(len);
        } else {
            let need_text = self.doc.npaytext as usize + len as usize;
            if need_text > self.doc.paytextcap as usize {
                let mut cap = self.doc.paytextcap;
                let q = pay_grow(self.mcxt, self.doc.paytext.cast(), &mut cap, 256, need_text, 1)?;
                (self.doc.paytext, self.doc.paytextcap) = (q.cast(), cap);
            }
            // SAFETY: `paytext` has room for `need_text` and `pay` has room for `npay + 1`.
            unsafe {
                if len > 0 {
                    let dst = opt_slice_mut(self.doc.paytext.cast::<u8>(), self.doc.paytextcap as usize);
                    dst[self.doc.npaytext as usize..need_text]
                        .copy_from_slice(opt_slice(bytes.cast::<u8>(), len as usize));
                }
                opt_slice_mut(self.doc.pay, self.doc.paycap as usize)[self.doc.npay as usize] =
                    CSiftShredPay { key, slot, off: self.doc.npaytext, len, tag, hslot: 0, ptr: ptr::null() };
            }
            self.doc.npay += 1;
            self.doc.npaytext += len;
        }

        if self.doc.pay_ht.is_null() {
            if self.doc.npay > PAY_HT_MIN_PAYLOADS {
                self.pay_ht_grow()?;
            }
        } else if self.doc.npay.saturating_mul(2) > self.doc.pay_ht_cap {
            self.pay_ht_grow()?;
        } else {
            self.doc.pay_ht_insert(self.doc.npay - 1);
        }
        Ok(())
    }
}
