//! C-ABI FFI exports for Format 1 string dictionaries: create, intern, find, order,
//! match, plain parser, and view (`src/col/api/predicate.h`, `src/col/f1/portable.h`),
//! replacing `src/col/f1/dict/{dict.c,order.c}` and plain helpers of `parse.c`.

use core::cell::RefCell;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::hash::{SIFT_FMIX64_A, SIFT_FMIX64_B, SIFT_XXP64_2, SIFT_XXP64_3, SIFT_XXP64_5};
use sift_pg_base::guard::opt_slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_col_api::format::{SIFT_COL_DICT_MAX_ENTRY, SIFT_COL_MAX_VALUE};

use crate::col::api::SiftColDef;
use crate::col::dict_order::cdict_sort;
use crate::host_helpers::{cstr_bytes, host_alloc, host_free, host_limit, host_realloc, write_err};
use sift_pg_base::c_host::sift_host_hash_bytes;

pub const DICT_MINCAP: u32 = 16;
const DICT_HASH_AFTER: u32 = 8;
const DICT_HASH_AFTER_SHARED: u32 = 1;
const DICT_ORDER_ROWS: u64 = 4;

pub use sift_pg_col::host::types::{SiftCDictC, SiftCDictLookC, SiftColDictC, SiftColValueC};

/// C-ABI mirror of `SiftCSorted` in `src/col/api/predicate.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCSortedC {
    pub n: u32,
    pub str_fn: unsafe extern "C" fn(ctx: *const c_void, pos: u32, len: *mut u32) -> *const c_char,
    pub ctx: *const c_void,
}

#[inline]
pub unsafe fn cdict_len(d: &SiftCDictC, code: u32) -> u32 {
    let idx = code as usize;
    // SAFETY: `d.off` has `d.n + 1` entries.
    unsafe { *d.off.add(idx + 1) - *d.off.add(idx) }
}

#[inline]
pub unsafe fn cdict_slice<'a>(d: &SiftCDictC, code: u32) -> &'a [u8] {
    let idx = code as usize;
    // SAFETY: `d.off[idx]..d.off[idx + 1]` lies within `d.bytes[..d.nbytes]`.
    unsafe {
        let start = *d.off.add(idx) as usize;
        let end = *d.off.add(idx + 1) as usize;
        if end == start {
            &[]
        } else {
            core::slice::from_raw_parts(d.bytes.add(start), end - start)
        }
    }
}

#[inline]
fn mix4_block(h: &mut [u64; 4], block: &[u8]) {
    for (k, hk) in h.iter_mut().enumerate() {
        let o = 8 * k;
        let x = u64::from_le_bytes([
            block[o],
            block[o + 1],
            block[o + 2],
            block[o + 3],
            block[o + 4],
            block[o + 5],
            block[o + 6],
            block[o + 7],
        ]);
        *hk = (*hk ^ x).wrapping_mul(SIFT_FMIX64_A);
        *hk ^= *hk >> 32;
    }
}

fn cdict_hash(s: &[u8]) -> u32 {
    if s.len() < 64 {
        // SAFETY: `s` is readable for `s.len()` bytes; host hash is infallible.
        return unsafe { sift_host_hash_bytes(s.as_ptr(), s.len()) };
    }
    let mut h = [
        (s.len() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15),
        SIFT_XXP64_2,
        SIFT_XXP64_3,
        SIFT_XXP64_5,
    ];
    let mut p = 0usize;
    while s.len() - p > 32 {
        mix4_block(&mut h, &s[p..p + 32]);
        p += 32;
    }
    mix4_block(&mut h, &s[s.len() - 32..]);
    let mut x = h[0] ^ h[1].rotate_left(17) ^ h[2].rotate_left(31) ^ h[3].rotate_left(47);
    x = x.wrapping_mul(SIFT_FMIX64_B);
    (x ^ (x >> 32)) as u32
}

#[inline]
fn cdict_put(d: &mut SiftCDictC, slot: u64) {
    let mask = d.nslots - 1;
    let mut i = ((slot >> 32) as u32) & mask;
    // SAFETY: `d.slots` has `d.nslots` entries and load <= 0.5.
    while unsafe { *d.slots.add(i as usize) } != 0 {
        i = (i + 1) & mask;
    }
    // SAFETY: `i < d.nslots`.
    unsafe { *d.slots.add(i as usize) = slot };
}

fn cdict_probe(d: &SiftCDictC, s: &[u8], hash: u32) -> *mut u64 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mask = d.nslots - 1;
        let mut i = hash & mask;
        loop {
            let u = *d.slots.add(i as usize);
            let c = u as u32;
            let eq = c != 0 && ((u >> 32) as u32) == hash && {
                let cand = cdict_slice(d, c - 1);
                cand == s
            };
            if c == 0 || eq {
                return d.slots.add(i as usize);
            }
            i = (i + 1) & mask;
        }
    }
}

fn cdict_ready(d: &mut SiftCDictC) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if !d.slots.is_null() && (d.n + 1) * 2 <= d.nslots {
            return;
        }
        let old = d.slots;
        let nold = d.nslots;
        let need = DICT_MINCAP.max(d.n + 1) * 2;
        d.nslots = need.next_power_of_two();
        d.slots = host_alloc(d.mcxt, (d.nslots as usize) * 8, 8, true).cast::<u64>();
        if d.slots.is_null() {
            return;
        }
        if !old.is_null() {
            for &u in opt_slice(old, nold as usize) {
                if u != 0 {
                    cdict_put(d, u);
                }
            }
            host_free(old);
        } else {
            for c in 0..d.n {
                let h = cdict_hash(cdict_slice(d, c));
                cdict_put(d, (u64::from(h) << 32) | u64::from(c + 1));
            }
        }
        if let Some(cb) = d.built {
            cb(d as *mut SiftCDictC, d.built_arg);
        }
    }
}

/// # Safety
/// `mcxt` must be null or a valid host `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdict_create(mcxt: *mut HostMemCtx) -> *mut SiftCDictC {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let d_ptr =
            host_alloc(mcxt, core::mem::size_of::<SiftCDictC>(), 8, true).cast::<SiftCDictC>();
        if d_ptr.is_null() {
            return ptr::null_mut();
        }
        let d = &mut *d_ptr;
        d.mcxt = mcxt;
        d.cap = DICT_MINCAP;
        d.off = host_alloc(mcxt, (d.cap as usize + 1) * 4, 4, true).cast::<u32>();
        d.bytescap = 256;
        d.bytes = host_alloc(mcxt, d.bytescap, 1, false).cast::<u8>();
        d_ptr
    }
}

/// # Safety
/// `d` must be a valid `SiftCDictC`.
pub unsafe fn cdict_reset(d: *mut SiftCDictC) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if d.is_null() {
            return;
        }
        let dr = &mut *d;
        dr.n = 0;
        dr.nbytes = 0;
        if !dr.off.is_null() {
            *dr.off = 0;
        }
        if !dr.slots.is_null() && dr.nslots > 0 {
            ptr::write_bytes(dr.slots, 0, dr.nslots as usize);
        }
    }
}

/// # Safety
/// `d` must be a valid `SiftCDictC`.
pub unsafe fn cdict_release(d: *mut SiftCDictC) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if d.is_null() {
            return;
        }
        let dr = &mut *d;

        host_free(core::mem::take(&mut dr.slots));
        host_free(core::mem::take(&mut dr.sorted));

        dr.nslots = 0;
        dr.finds = 0;
        dr.tests = 0;
        dr.n = 0;
        dr.nbytes = 0;
        dr.cap = DICT_MINCAP;
        dr.off = host_realloc(dr.off.cast(), (dr.cap as usize + 1) * 4).cast::<u32>();
        if !dr.off.is_null() {
            *dr.off = 0;
        }
        dr.bytescap = 256;
        dr.bytes = host_realloc(dr.bytes.cast(), dr.bytescap).cast::<u8>();
    }
}

thread_local! {
    static LEAF_LABEL_BUF: RefCell<[u8; 256]> = const { RefCell::new([0u8; 256]) };
}

/// # Safety
/// `leaf` must be null or a valid `SiftColDef`.
pub unsafe extern "C" fn sift_cleaf_label(leaf: *const SiftColDef) -> *const c_char {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if leaf.is_null() {
            return c"a sift_col column".as_ptr();
        }
        let lr = &*leaf;
        if lr.name.is_null() {
            return c"a sift_col column".as_ptr();
        }
        let name = String::from_utf8_lossy(cstr_bytes(lr.name));
        let path = String::from_utf8_lossy(cstr_bytes(lr.path));
        let formatted = if path.is_empty() {
            format!("the sift_col column \"{name}\"")
        } else {
            format!("the sift_col column \"{name}\", path {path}")
        };
        LEAF_LABEL_BUF.with(|cell| {
            let mut buf = cell.borrow_mut();
            let take = formatted.len().min(buf.len() - 1);
            buf[..take].copy_from_slice(&formatted.as_bytes()[..take]);
            buf[take] = 0;
            buf.as_ptr().cast::<c_char>()
        })
    }
}

/// Non-longjmping Rust backing for `sift_cdict_intern` (`src/col/api/predicate.h`).
///
/// Returns `u32::MAX` and populates `err` (`SiftStatus::ErrLimit`) if a value or
/// unit exceeds `string_bytes`.
///
/// # Safety
/// `d` must be valid; `s` must be readable for `len` bytes; `err` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cdict_intern(
    d: *mut SiftCDictC,
    s: *const c_char,
    len: u32,
    err: *mut SiftErrBuf,
) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if d.is_null() {
            return u32::MAX;
        }
        let dr = &mut *d;
        let max_value = host_limit(c"string_bytes", SIFT_COL_MAX_VALUE as i64).max(0) as u64;
        let hint = "Leave the column out of the index, or index left(column, N) or a hash of it.";
        if u64::from(len) > max_value {
            let label = String::from_utf8_lossy(cstr_bytes(sift_cleaf_label(dr.leaf)));
            let msg =
                format!("a value of {len} bytes does not fit {label} (at most {max_value} bytes)");
            write_err(err, SiftStatus::ErrLimit, &msg, "", hint);
            return u32::MAX;
        }
        cdict_ready(dr);
        let slice = opt_slice(s.cast::<u8>(), len as usize);
        let hash = cdict_hash(slice);
        let slot_ptr = cdict_probe(dr, slice, hash);
        let existing = (*slot_ptr) as u32;
        if existing != 0 {
            return existing - 1;
        }
        if (dr.nbytes as u64) + u64::from(len) > max_value {
            let label = String::from_utf8_lossy(cstr_bytes(sift_cleaf_label(dr.leaf)));
            let msg = format!("the strings of one unit of {label} exceed {max_value} bytes");
            write_err(err, SiftStatus::ErrLimit, &msg, "", hint);
            return u32::MAX;
        }
        if dr.n == dr.cap {
            dr.cap *= 2;
            dr.off = host_realloc(dr.off.cast(), (dr.cap as usize + 1) * 4).cast::<u32>();
        }
        if dr.nbytes + (len as usize) > dr.bytescap {
            dr.bytescap = (dr.bytescap * 2).max(dr.nbytes + (len as usize));
            dr.bytes = host_realloc(dr.bytes.cast(), dr.bytescap).cast::<u8>();
        }
        if !dr.sorted.is_null() {
            host_free(dr.sorted);
            dr.sorted = ptr::null_mut();
        }
        if !slice.is_empty() {
            sift_pg_base::guard::write_slice(dr.bytes.add(dr.nbytes), slice.as_ref());
        }
        dr.nbytes += slice.len();
        *dr.off.add(dr.n as usize + 1) = dr.nbytes as u32;
        *slot_ptr = (u64::from(hash) << 32) | u64::from(dr.n + 1);
        let code = dr.n;
        dr.n += 1;
        code
    }
}

/// # Safety
/// `d` must be valid; `s` must be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdict_find(d: *mut SiftCDictC, s: *const c_char, len: u32) -> i64 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if d.is_null() {
            return -1;
        }
        let dr = &mut *d;
        if dr.n == 0 {
            return -1;
        }
        if !dr.look.is_null() {
            return ((*dr.look).find)(dr.look, s, len);
        }
        let slice = opt_slice(s.cast::<u8>(), len as usize);
        let threshold = if dr.built.is_some() {
            DICT_HASH_AFTER_SHARED
        } else {
            DICT_HASH_AFTER
        };
        if dr.slots.is_null() && dr.finds < threshold {
            dr.finds += 1;
            for c in 0..dr.n {
                if cdict_slice(dr, c) == slice {
                    return i64::from(c);
                }
            }
            return -1;
        }
        cdict_ready(dr);
        let hash = cdict_hash(slice);
        let slot = (*cdict_probe(dr, slice, hash)) as u32;
        i64::from(slot) - 1
    }
}

/// # Safety
/// `a` and `b` must be readable for `alen` and `blen` bytes respectively.
/// # Safety
/// `mcxt` must be null or valid.
pub unsafe extern "C" fn sift_cdict_plain_begin(mcxt: *mut HostMemCtx, n: u32) -> *mut SiftCDictC {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let d_ptr = sift_cdict_create(mcxt);
        if d_ptr.is_null() {
            return ptr::null_mut();
        }
        let d = &mut *d_ptr;
        host_free(d.off);
        d.n = n;
        d.cap = n.max(DICT_MINCAP);
        d.off = host_alloc(mcxt, (d.cap as usize + 1) * 4, 4, false).cast::<u32>();
        d_ptr
    }
}

/// # Safety
/// `d` must be created by `sift_cdict_plain_begin`; `mcxt` must be valid.
pub unsafe extern "C" fn sift_cdict_plain_bytes(
    d: *mut SiftCDictC,
    mcxt: *mut HostMemCtx,
    room: u64,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if d.is_null() {
            return false;
        }
        let dr = &mut *d;
        let (o0, on) = (*dr.off, *dr.off.add(dr.n as usize));
        if o0 != 0 || u64::from(on) > room {
            return false;
        }
        dr.nbytes = on as usize;
        dr.bytescap = dr.nbytes.max(256);
        host_free(dr.bytes);
        dr.bytes = host_alloc(mcxt, dr.bytescap, 1, false).cast::<u8>();
        !dr.bytes.is_null()
    }
}

/// # Safety
/// `d` must be valid with `d.off` populated for `0..=d.n`.
pub unsafe extern "C" fn sift_cdict_plain_valid(d: *const SiftCDictC) -> bool {
    if d.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `d`.
    let dr = unsafe { &*d };
    // SAFETY: `d.off` holds `d.n + 1` entries.
    let offs = unsafe { core::slice::from_raw_parts(dr.off, dr.n as usize + 1) };
    for c in 0..(dr.n as usize) {
        if offs[c + 1] < offs[c] || (offs[c + 1] - offs[c]) as usize > SIFT_COL_DICT_MAX_ENTRY {
            return false;
        }
    }
    true
}

unsafe extern "C" fn cdict_order_cb(octx: *const c_void, rows: u64) -> *const u32 {
    // SAFETY: `octx` is a valid `*mut SiftCDictC` set by `sift_cdict_view`.
    let d = unsafe { &mut *octx.cast_mut().cast::<SiftCDictC>() };
    if d.sorted.is_null() {
        d.orows = d.orows.saturating_add(rows);
        if d.orows >= DICT_ORDER_ROWS * u64::from(d.n) {
            // SAFETY: `d` is valid.
            unsafe { cdict_sort(d) };
        }
    }
    d.sorted
}

/// # Safety
/// `d` and `view` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdict_view(d: *const SiftCDictC, id: u64, view: *mut SiftColDictC) {
    if d.is_null() || view.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `d` and writable `view`.
    unsafe {
        let dr = &*d;
        *view = SiftColDictC {
            n: dr.n,
            off: dr.off,
            bytes: dr.bytes.cast::<c_char>(),
            id,
            order: Some(cdict_order_cb),
            octx: d.cast(),
            get: None,
            gctx: ptr::null(),
        };
    }
}
