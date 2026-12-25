//! Format 1 connected indexes (`src/col/f1/conn/{conn,decl,fill,found,journal_ops,keys,probe}.c` cutover).

pub mod conn_driver;
pub mod decl;
pub mod fill_found;
pub mod keys_probe;

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use std::collections::HashMap;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::host_helpers::{host_alloc, host_free};
use crate::r3_f1_bm_ffi::abi::{SIFT_SEG_IMMUTABLE, SiftConnStampC, sift_r3_mcxt_current};

pub const SIFT_CONN_OK: c_int = 0;
pub const SIFT_CONN_NO_JOURNAL: c_int = 1;
pub const SIFT_CONN_NOT_COMPLETE: c_int = 2;
pub const SIFT_CONN_LINEAGE: c_int = 3;
pub const SIFT_CONN_TRIMMED: c_int = 4;
pub const SIFT_CONN_SNAPSHOT: c_int = 5;
pub const SIFT_CONN_OLDER: c_int = 6;
pub const SIFT_CONN_AGED: c_int = 7;
pub const SIFT_CONN_OVERFLOW: c_int = 8;

pub const SIFT_CONN_STAMP_CLEAN: u32 = 2;
pub const SIFT_TOMB_TAG_MAX: u32 = 16_383;
pub const SIFT_PJ_TAG_WORDS: usize = 4;
pub const CONN_TAGS_MAX_KEYS: u32 = 2048;
pub const CONN_AGE_MAX: u32 = 1u32 << 30;
pub const SIFT_TOMB_KEYCHG: u8 = 4;
pub const SIFT_TOMB_KEYADD: u8 = 5;
pub const SIFT_TOMB_KEY_WITNESS: u16 = 0x0001;
pub const SIFT_TOMB_KEPT: u16 = 0x0002;
pub const SIFT_TOMB_TAG_SHIFT: u32 = 2;

/// C-ABI mirror of `SiftConnGen` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftConnGenC {
    pub lineage: u64,
    pub records: u64,
    pub trim: u32,
    pub _pad: u32,
}

/// C-ABI mirror of `SiftConnKeys` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftConnKeysC {
    pub keys: *mut i64,
    pub kept: *mut bool,
    pub added: *mut bool,
    pub n: u32,
    pub cap: u32,
    pub nkept: u64,
}

impl Default for SiftConnKeysC {
    fn default() -> Self {
        Self {
            keys: ptr::null_mut(),
            kept: ptr::null_mut(),
            added: ptr::null_mut(),
            n: 0,
            cap: 0,
            nkept: 0,
        }
    }
}

/// C-ABI mirror of `SiftConnTags` (2104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftConnTagsC {
    pub att: i16,
    pub all: bool,
    pub saw_untagged: bool,
    pub n: u32,
    pub fill: Option<unsafe extern "C" fn(*mut SiftConnTagsC, *mut c_void)>,
    pub arg: *mut c_void,
    pub page_tags: [u64; SIFT_PJ_TAG_WORDS],
    pub map: [u8; (SIFT_TOMB_TAG_MAX as usize + 8) / 8],
}

/// C-ABI mirror of `SiftConnSpec` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftConnSpecC {
    pub fk: *mut c_char,
    pub parent_schema: *mut c_char,
    pub parent_table: *mut c_char,
    pub parent_key: *mut c_char,
}

/// C-ABI mirror of `SiftConnSpecs` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftConnSpecsC {
    pub n: c_int,
    pub automatic: bool,
    pub _pad: [u8; 3],
    pub c: [*mut SiftConnSpecC; 8],
}

/// Compact tomb record summary passed out of PG journal walk hook.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ConnTombRecC {
    pub succ: u64,
    pub xid: u32,
    pub flags: u16,
    pub kind: u8,
    pub _pad: u8,
}

const _: () = assert!(size_of::<SiftConnGenC>() == 24);
const _: () = assert!(size_of::<SiftConnKeysC>() == 40);
const _: () = assert!(offset_of!(SiftConnKeysC, nkept) == 32);
const _: () = assert!(size_of::<SiftConnTagsC>() == 2104);
const _: () = assert!(offset_of!(SiftConnTagsC, page_tags) == 24);
const _: () = assert!(offset_of!(SiftConnTagsC, map) == 56);
const _: () = assert!(size_of::<SiftConnSpecC>() == 32);
const _: () = assert!(size_of::<SiftConnSpecsC>() == 72);

unsafe extern "C" {
    pub(crate) fn sift_r3_conn_journal_info(
        heap: *mut c_void,
        index: *mut c_void,
        snap: *mut c_void,
        why_out: *mut c_int,
        lineage_out: *mut u64,
        trim_out: *mut u32,
        tagatt_out: *mut i16,
        snap_xmin_out: *mut u32,
        next_xid_out: *mut u32,
        log_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_conn_gen_of(
        index: *mut c_void,
        gen_out: *mut SiftConnGenC,
        ok_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_conn_walk_begin(
        index: *mut c_void,
        log: *mut c_void,
        xmin: u32,
        adds: bool,
        tags: *const SiftConnTagsC,
        tagatt: i16,
        walk_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_conn_walk_next(
        walk: *mut c_void,
        rec_out: *mut ConnTombRecC,
        has_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_conn_walk_end(walk: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_r3_conn_xid_aborted(
        xid: u32,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_conn_tags_fill_cb(
        tags: *mut SiftConnTagsC,
        index: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_r3_conn_keymap_hashes(
        km: *mut c_void,
        keys: *const i64,
        nkeys: u32,
        words_out: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
fn xid_is_normal(x: u32) -> bool {
    x >= 3
}

#[inline]
fn xid_precedes(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

#[inline]
pub(crate) fn conn_key_tag(key: i64) -> u16 {
    (1 + (((key as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15u64) >> 50)
        % u64::from(SIFT_TOMB_TAG_MAX))) as u16
}

#[inline]
fn journal_tag_set(page_tags: &mut [u64; SIFT_PJ_TAG_WORDS], tag: u16) {
    let bit = (tag as usize) & (SIFT_PJ_TAG_WORDS * 64 - 1);
    page_tags[bit / 64] |= 1u64 << (bit % 64);
}

struct ConnJournalInfo {
    why: c_int,
    lineage: u64,
    trim: u32,
    tagatt: i16,
    snap_xmin: u32,
    next_xid: u32,
    log: *mut c_void,
}

unsafe fn read_conn_journal_info(
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
) -> Result<ConnJournalInfo, SiftError> {
    let mut info = ConnJournalInfo {
        why: 0,
        lineage: 0,
        trim: 0,
        tagatt: 0,
        snap_xmin: 0,
        next_xid: 0,
        log: ptr::null_mut(),
    };
    crate::guard::host_try(|eb| {
        // SAFETY: caller guarantees valid pointers for `sift_r3_conn_journal_info`.
        unsafe {
            sift_r3_conn_journal_info(
                heap,
                index,
                snap,
                &mut info.why,
                &mut info.lineage,
                &mut info.trim,
                &mut info.tagatt,
                &mut info.snap_xmin,
                &mut info.next_xid,
                &mut info.log,
                eb,
            )
        }
    })?;
    Ok(info)
}

pub(crate) unsafe fn conn_vouch_impl(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: &SiftConnStampC,
    snap: *mut c_void,
) -> Result<(c_int, *mut c_void, i16), SiftError> {
    // SAFETY: `heap`, `index`, `snap` are valid.
    let ConnJournalInfo {
        why,
        lineage,
        trim,
        tagatt,
        snap_xmin,
        next_xid,
        log,
    } = unsafe { read_conn_journal_info(heap, index, snap)? };
    if why != SIFT_CONN_OK {
        return Ok((why, ptr::null_mut(), 0));
    }
    if lineage != stamp.lineage {
        return Ok((SIFT_CONN_LINEAGE, ptr::null_mut(), 0));
    }
    if !xid_is_normal(stamp.xmin) || xid_precedes(stamp.xmin, next_xid.wrapping_sub(CONN_AGE_MAX)) {
        return Ok((SIFT_CONN_AGED, ptr::null_mut(), 0));
    }
    if xid_is_normal(trim) && xid_precedes(stamp.xmin, trim) {
        return Ok((SIFT_CONN_TRIMMED, ptr::null_mut(), 0));
    }
    if xid_precedes(snap_xmin, stamp.xmin) {
        return Ok((SIFT_CONN_OLDER, ptr::null_mut(), 0));
    }
    Ok((SIFT_CONN_OK, log, tagatt))
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn conn_changed_impl(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: &SiftConnStampC,
    snap: *mut c_void,
    cap: u32,
    adds: bool,
    mode: c_int, // 0 = CHANGED, 1 = HEAP_CHANGED, 2 = MOVED
    tags: *mut SiftConnTagsC,
    out: *mut SiftConnKeysC,
) -> Result<c_int, SiftError> {
    // SAFETY: `out` is valid and within bounds per caller contract.
    unsafe { *out = SiftConnKeysC::default() };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `conn_vouch_impl`.
    let (why, log, tagatt) = unsafe { conn_vouch_impl(heap, index, stamp, snap)? };
    if why != SIFT_CONN_OK {
        return Ok(why);
    }
    let mut walk: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    crate::guard::host_try(|eb| {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_conn_walk_begin`.
        unsafe {
            sift_r3_conn_walk_begin(index, log, stamp.xmin, adds, tags, tagatt, &mut walk, eb)
        }
    })?;
    let mut map: HashMap<i64, (bool, bool)> = HashMap::with_capacity(64);
    let mut nkept = 0u64;
    let mut last_xid = 0u32;
    let mut last_void = false;
    let mut overflow = false;

    let walk_res = (|| -> Result<(), SiftError> {
        loop {
            let mut rec = ConnTombRecC::default();
            let mut has = false;
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_conn_walk_next`.
                unsafe { sift_r3_conn_walk_next(walk, &mut rec, &mut has, eb) }
            })?;
            if !has {
                break;
            }
            let witness = (rec.flags & SIFT_TOMB_KEY_WITNESS) != 0;
            let keeps = (rec.flags & SIFT_TOMB_KEPT) != 0;
            if (rec.kind != SIFT_TOMB_KEYCHG && !(adds && rec.kind == SIFT_TOMB_KEYADD))
                || xid_precedes(rec.xid, stamp.xmin)
                || (witness && mode != 1)
            {
                continue;
            }
            if !tags.is_null() {
                // SAFETY: `tags` is valid and properly aligned per caller contract.
                let tr = unsafe { &mut *tags };
                let tag = (rec.flags >> SIFT_TOMB_TAG_SHIFT) & (SIFT_TOMB_TAG_MAX as u16);
                let wanted = if tag == 0 || tr.att != tagatt {
                    tr.saw_untagged = true;
                    true
                } else {
                    if tr.fill.is_some() {
                        crate::guard::host_try(|eb| {
                            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_conn_tags_fill_cb`.
                            unsafe { sift_r3_conn_tags_fill_cb(tags, index, eb) }
                        })?;
                    }
                    tr.all || ((tr.map[(tag / 8) as usize] >> (tag % 8)) & 1) != 0
                };
                if !wanted {
                    continue;
                }
            }
            if mode == 2 && keeps {
                nkept += 1;
                continue;
            }
            if rec.xid != last_xid {
                last_xid = rec.xid;
                crate::guard::host_try(|eb| {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_conn_xid_aborted`.
                    unsafe { sift_r3_conn_xid_aborted(last_xid, &mut last_void, eb) }
                })?;
            }
            if last_void {
                continue;
            }
            let key = rec.succ as i64;
            let is_add = rec.kind == SIFT_TOMB_KEYADD;
            let kept_flag = keeps || witness;
            if let Some(e) = map.get_mut(&key) {
                e.0 &= kept_flag;
                e.1 |= is_add;
            } else {
                if map.len() as u32 >= cap {
                    overflow = true;
                    break;
                }
                map.insert(key, (kept_flag, is_add));
            }
        }
        Ok(())
    })();
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_conn_walk_end`.
    let _ = unsafe { sift_r3_conn_walk_end(walk, &mut eb) };
    walk_res?;
    if overflow {
        return Ok(SIFT_CONN_OVERFLOW);
    }
    let nk = map.len();
    if nk > 0 {
        let mut items: Vec<(i64, bool, bool)> =
            map.into_iter().map(|(k, (kp, ad))| (k, kp, ad)).collect();
        items.sort_unstable_by_key(|&(k, _, _)| k);
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_current`.
        let cur = unsafe { sift_r3_mcxt_current() };
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `host_alloc`.
        let kbuf: *mut i64 = unsafe { host_alloc(cur, nk * size_of::<i64>(), 8, false) }.cast();
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `host_alloc`.
        let kpbuf: *mut bool = unsafe { host_alloc(cur, nk * size_of::<bool>(), 1, false) }.cast();
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `host_alloc`.
        let adbuf: *mut bool = unsafe { host_alloc(cur, nk * size_of::<bool>(), 1, false) }.cast();
        for (i, &(k, kp, ad)) in items.iter().enumerate() {
            // SAFETY: `kbuf.add` is valid and within bounds per caller contract.
            unsafe {
                *kbuf.add(i) = k;
                *kpbuf.add(i) = kp;
                *adbuf.add(i) = ad;
            }
        }
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe {
            *out = SiftConnKeysC {
                keys: kbuf,
                kept: kpbuf,
                added: adbuf,
                n: nk as u32,
                cap: nk as u32,
                nkept,
            };
        }
    } else {
        // SAFETY: `out` is valid and non-null per caller contract.
        unsafe { (*out).nkept = nkept };
    }
    let _ = SIFT_SEG_IMMUTABLE;
    Ok(SIFT_CONN_OK)
}

/* ---------- FFI entrypoints ---------- */

/// Pure C-ABI export for `sift_conn_why_name`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_conn_why_name(why: c_int) -> *const c_char {
    const NAMES: [&core::ffi::CStr; 9] = [
        c"ok",
        c"no journal",
        c"log not complete",
        c"other lineage",
        c"trimmed",
        c"snapshot",
        c"snapshot older than the stamp",
        c"stamp aged",
        c"too many changed keys",
    ];
    NAMES.get(why as usize).copied().unwrap_or(c"ok").as_ptr()
}

/// Pure C-ABI export for `sift_conn_has`.
///
/// # Safety
/// `k` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_has(k: *const SiftConnKeysC, key: i64) -> bool {
    // SAFETY: `k` is valid and properly aligned per caller contract.
    let kr = unsafe { &*k };
    if kr.n == 0 || kr.keys.is_null() {
        return false;
    }
    // SAFETY: `kr.keys` is valid and readable for the slice length.
    let sl = unsafe { core::slice::from_raw_parts(kr.keys, kr.n as usize) };
    sl.binary_search(&key).is_ok()
}

/// Pure C-ABI export for `sift_conn_keys_free`.
///
/// # Safety
/// `k` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_keys_free(k: *mut SiftConnKeysC) {
    // SAFETY: `k` is valid and properly aligned per caller contract.
    let kr = unsafe { &mut *k };
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `host_free`.
    unsafe {
        if !kr.keys.is_null() {
            host_free(kr.keys.cast());
        }
        if !kr.kept.is_null() {
            host_free(kr.kept.cast());
        }
        if !kr.added.is_null() {
            host_free(kr.added.cast());
        }
    }
    *kr = SiftConnKeysC::default();
}

/// Pure C-ABI export for `sift_conn_tags_add`.
///
/// # Safety
/// `t` and `keys` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_tags_add(t: *mut SiftConnTagsC, keys: *const i64, nkeys: u32) {
    // SAFETY: `t` is valid and properly aligned per caller contract.
    let tr = unsafe { &mut *t };
    tr.all |= tr.n.saturating_add(nkeys) > CONN_TAGS_MAX_KEYS;
    tr.n = tr.n.saturating_add(nkeys);
    if tr.all {
        return;
    }
    for i in 0..(nkeys as usize) {
        // SAFETY: `keys.add` is valid and within bounds per caller contract.
        let tag = conn_key_tag(unsafe { *keys.add(i) });
        tr.map[(tag / 8) as usize] |= 1u8 << (tag % 8);
        journal_tag_set(&mut tr.page_tags, tag);
    }
}

/// Pure C-ABI export for `sift_conn_tags_lazy`.
///
/// # Safety
/// Must be called with valid PG CurrentMemoryContext.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_conn_tags_lazy(
    att: i16,
    fill: Option<unsafe extern "C" fn(*mut SiftConnTagsC, *mut c_void)>,
    arg: *mut c_void,
) -> *mut SiftConnTagsC {
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_current`.
    let cur = unsafe { sift_r3_mcxt_current() };
    let t: *mut SiftConnTagsC =
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `host_alloc`.
        unsafe { host_alloc(cur, size_of::<SiftConnTagsC>(), 8, true) }.cast();
    // SAFETY: `t` is valid and non-null per caller contract.
    unsafe {
        (*t).att = att;
        (*t).fill = fill;
        (*t).arg = arg;
    }
    t
}

/// FFI entrypoint for `sift_conn_tags`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_tags(
    att: i16,
    keys: *const i64,
    nkeys: u32,
    km: *mut c_void,
    out: *mut *mut SiftConnTagsC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        if nkeys > CONN_TAGS_MAX_KEYS {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `null_mut`.
            unsafe { *out = ptr::null_mut() };
            return Ok(());
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_conn_tags_lazy`, `null_mut`.
        let t = unsafe { sift_conn_tags_lazy(att, None, ptr::null_mut()) };
        if km.is_null() {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_conn_tags_add`.
            unsafe { sift_conn_tags_add(t, keys, nkeys) };
        } else if nkeys > 0 {
            let mut words = vec![0i64; nkeys as usize];
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_conn_keymap_hashes`.
                unsafe { sift_r3_conn_keymap_hashes(km, keys, nkeys, words.as_mut_ptr(), eb) }
            })?;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_conn_tags_add`.
            unsafe { sift_conn_tags_add(t, words.as_ptr(), nkeys) };
        }
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = t };
        Ok(())
    })
}

/// FFI entrypoint for `sift_conn_take`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_take(
    heap: *mut c_void,
    index: *mut c_void,
    resolve: *mut c_void,
    stamp: *mut SiftConnStampC,
    gen_out: *mut SiftConnGenC,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `heap`, `index`, `resolve` are valid.
        let ConnJournalInfo {
            why,
            lineage,
            trim,
            tagatt: _,
            snap_xmin,
            next_xid: _,
            log: _,
        } = unsafe { read_conn_journal_info(heap, index, resolve)? };
        if why != SIFT_CONN_OK {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = why };
            return Ok(());
        }
        if xid_is_normal(trim) && xid_precedes(snap_xmin, trim) {
            // SAFETY: `out` is valid and within bounds per caller contract.
            unsafe { *out = SIFT_CONN_TRIMMED };
            return Ok(());
        }
        // SAFETY: `stamp` is valid and within bounds per caller contract.
        unsafe {
            *stamp = SiftConnStampC {
                lineage,
                xmin: snap_xmin,
                reserved: 0,
            };
        }
        if !gen_out.is_null() {
            let mut ok = false;
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_conn_gen_of`.
                unsafe { sift_r3_conn_gen_of(index, gen_out, &mut ok, eb) }
            })?;
        }
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = SIFT_CONN_OK };
        Ok(())
    })
}

/// FFI entrypoint for `sift_conn_gen`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_gen(
    index: *mut c_void,
    gen_out: *mut SiftConnGenC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_conn_gen_of`.
            unsafe { sift_r3_conn_gen_of(index, gen_out, out, eb) }
        })
    })
}

/// FFI entrypoint for `sift_conn_vouches`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_conn_vouches(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: *const SiftConnStampC,
    snap: *mut c_void,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `conn_vouch_impl`.
        let (why, _, _) = unsafe { conn_vouch_impl(heap, index, &*stamp, snap)? };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = why };
        Ok(())
    })
}

/// FFI entrypoint for `sift_conn_changed_by` / `_changed` / `_moved`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_conn_changed(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: *const SiftConnStampC,
    snap: *mut c_void,
    cap: u32,
    adds: bool,
    mode: c_int,
    tags: *mut SiftConnTagsC,
    keys_out: *mut SiftConnKeysC,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `conn_changed_impl`.
        let why = unsafe {
            conn_changed_impl(heap, index, &*stamp, snap, cap, adds, mode, tags, keys_out)?
        };
        // SAFETY: `out` is valid and within bounds per caller contract.
        unsafe { *out = why };
        Ok(())
    })
}
