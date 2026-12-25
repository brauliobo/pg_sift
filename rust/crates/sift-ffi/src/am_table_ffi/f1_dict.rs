//! C-ABI FFI exports for Format 1 string dictionaries: create, intern, find, order,
//! match, plain parser, and view (`src/col/api/predicate.h`, `src/col/f1/enc/enc.h`),
//! replacing `src/col/f1/dict/{dict.c,order.c}` and plain helpers of `parse.c`.

use crate::guard::opt_slice;
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::hash::SIFT_FMIX64_A;
use sift_abi::hash::SIFT_FMIX64_B;
use sift_abi::hash::SIFT_XXP64_2;
use sift_abi::hash::SIFT_XXP64_3;
use sift_abi::hash::SIFT_XXP64_5;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_col_api::format::{SIFT_COL_DICT_MAX_ENTRY, SIFT_COL_MAX_VALUE};

use crate::am_table_ffi::col_api::SiftColDef;
use crate::am_table_ffi::f1_dict_order::cdict_sort;
use crate::am_table_ffi::host_helpers::{
    cstr_bytes, host_alloc, host_free, host_limit, host_realloc, write_err,
};
use crate::c_host::sift_host_hash_bytes;

pub const DICT_MINCAP: u32 = 16;
const DICT_HASH_AFTER: u32 = 8;
const DICT_HASH_AFTER_SHARED: u32 = 1;
const DICT_ORDER_ROWS: u64 = 4;

/// C-ABI mirror of `SiftColValue` in `src/col/api/leaf.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColValueC {
    pub v: usize,
    pub len: u32,
    pub lo: i64,
    pub isnull: bool,
    pub overflow: bool,
    pub xp: *const c_char,
    pub xplen: u32,
    pub tag: u8,
}

impl SiftColValueC {
    #[inline]
    pub fn as_str_ptr(&self) -> *const u8 {
        self.v as *const u8
    }
}

/// C-ABI mirror of `SiftCDictLook` in `src/col/api/predicate.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCDictLookC {
    pub find: unsafe extern "C" fn(look: *const SiftCDictLookC, s: *const c_char, len: u32) -> i64,
    pub match_fn: unsafe extern "C" fn(
        look: *const SiftCDictLookC,
        op: c_int,
        c: *const SiftColValueC,
        nvals: c_int,
        lut: *mut u64,
    ) -> u32,
    pub str_fn: unsafe extern "C" fn(
        look: *const SiftCDictLookC,
        code: u32,
        len: *mut u32,
    ) -> *const c_char,
}

/// C-ABI mirror of `SiftCDict` in `src/col/api/predicate.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCDictC {
    pub mcxt: *mut HostMemCtx,
    pub n: u32,
    pub cap: u32,
    pub off: *mut u32,
    pub bytes: *mut u8,
    pub nbytes: usize,
    pub bytescap: usize,
    pub slots: *mut u64,
    pub nslots: u32,
    pub finds: u32,
    pub tests: u32,
    pub orows: u64,
    pub sorted: *mut u32,
    pub built: Option<unsafe extern "C" fn(d: *mut SiftCDictC, arg: *mut c_void)>,
    pub built_arg: *mut c_void,
    pub blocked: bool,
    pub stored_order: bool,
    pub look: *const SiftCDictLookC,
    pub rows: *mut u32,
    pub hashed: bool,
    pub packperm: bool,
    pub leaf1: c_int,
    pub leaf: *const SiftColDef,
    pub scan: bool,
    pub lz4_blocks: bool,
    pub tsig: bool,
}

/// C-ABI mirror of `SiftCSorted` in `src/col/api/predicate.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCSortedC {
    pub n: u32,
    pub str_fn: unsafe extern "C" fn(ctx: *const c_void, pos: u32, len: *mut u32) -> *const c_char,
    pub ctx: *const c_void,
}

/// C-ABI mirror of `SiftColDict` in `src/col/api/source.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColDictC {
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
    pub id: u64,
    pub order: Option<unsafe extern "C" fn(octx: *const c_void, rows: u64) -> *const u32>,
    pub octx: *const c_void,
    pub get: Option<
        unsafe extern "C" fn(
            gctx: *const c_void,
            code: u32,
            len: *mut u32,
            buf: *mut c_char,
        ) -> *const c_char,
    >,
    pub gctx: *const c_void,
}

#[inline]
pub(crate) unsafe fn cdict_len(d: &SiftCDictC, code: u32) -> u32 {
    let idx = code as usize;
    // SAFETY: `d.off` has `d.n + 1` entries.
    unsafe { *d.off.add(idx + 1) - *d.off.add(idx) }
}

#[inline]
pub(crate) unsafe fn cdict_slice<'a>(d: &SiftCDictC, code: u32) -> &'a [u8] {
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
unsafe fn cdict_put(d: &mut SiftCDictC, slot: u64) {
    let mask = d.nslots - 1;
    let mut i = ((slot >> 32) as u32) & mask;
    // SAFETY: `d.slots` has `d.nslots` entries and load <= 0.5.
    while unsafe { *d.slots.add(i as usize) } != 0 {
        i = (i + 1) & mask;
    }
    // SAFETY: `i < d.nslots`.
    unsafe { *d.slots.add(i as usize) = slot };
}

unsafe fn cdict_probe(d: &SiftCDictC, s: &[u8], hash: u32) -> *mut u64 {
    let mask = d.nslots - 1;
    let mut i = hash & mask;
    loop {
        // SAFETY: `i < d.nslots`.
        let u = unsafe { *d.slots.add(i as usize) };
        let c = u as u32;
        let eq = c != 0 && ((u >> 32) as u32) == hash && {
            // SAFETY: `c - 1 < d.n`.
            let cand = unsafe { cdict_slice(d, c - 1) };
            cand == s
        };
        if c == 0 || eq {
            // SAFETY: `i < d.nslots`.
            return unsafe { d.slots.add(i as usize) };
        }
        i = (i + 1) & mask;
    }
}

unsafe fn cdict_ready(d: &mut SiftCDictC) {
    if !d.slots.is_null() && (d.n + 1) * 2 <= d.nslots {
        return;
    }
    let old = d.slots;
    let nold = d.nslots;
    let need = DICT_MINCAP.max(d.n + 1) * 2;
    d.nslots = need.next_power_of_two();
    // SAFETY: allocates `d.nslots` zeroed u64s in `d.mcxt`.
    d.slots = unsafe { host_alloc(d.mcxt, (d.nslots as usize) * 8, 8, true) }.cast::<u64>();
    if d.slots.is_null() {
        return;
    }
    if !old.is_null() {
        for i in 0..(nold as usize) {
            // SAFETY: `i < nold`.
            let u = unsafe { *old.add(i) };
            if u != 0 {
                // SAFETY: `d.slots` was just allocated.
                unsafe { cdict_put(d, u) };
            }
        }
        // SAFETY: `old` was allocated via host allocator.
        unsafe { host_free(old.cast()) };
    } else {
        for c in 0..d.n {
            // SAFETY: `c < d.n`.
            let h = cdict_hash(unsafe { cdict_slice(d, c) });
            // SAFETY: `d.slots` was just allocated.
            unsafe { cdict_put(d, (u64::from(h) << 32) | u64::from(c + 1)) };
        }
    }
    if let Some(cb) = d.built {
        // SAFETY: host callback registered on `d`.
        unsafe { cb(d as *mut SiftCDictC, d.built_arg) };
    }
}

/// # Safety
/// `mcxt` must be null or a valid host `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdict_create(mcxt: *mut HostMemCtx) -> *mut SiftCDictC {
    // SAFETY: allocates zeroed `SiftCDictC` in `mcxt`.
    let d_ptr = unsafe { host_alloc(mcxt, core::mem::size_of::<SiftCDictC>(), 8, true) }
        .cast::<SiftCDictC>();
    if d_ptr.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `d_ptr` was just allocated.
    let d = unsafe { &mut *d_ptr };
    d.mcxt = mcxt;
    d.cap = DICT_MINCAP;
    // SAFETY: allocates `off` and `bytes` in `mcxt`.
    d.off = unsafe { host_alloc(mcxt, (d.cap as usize + 1) * 4, 4, true) }.cast::<u32>();
    d.bytescap = 256;
    // SAFETY: allocates `bytes` in `mcxt`.
    d.bytes = unsafe { host_alloc(mcxt, d.bytescap, 1, false) }.cast::<u8>();
    d_ptr
}

/// # Safety
/// `d` must be a valid `SiftCDictC`.
pub(crate) unsafe fn cdict_reset(d: *mut SiftCDictC) {
    if d.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `d`.
    let dr = unsafe { &mut *d };
    dr.n = 0;
    dr.nbytes = 0;
    if !dr.off.is_null() {
        // SAFETY: `dr.off` has at least 1 entry.
        unsafe { *dr.off = 0 };
    }
    if !dr.slots.is_null() && dr.nslots > 0 {
        // SAFETY: `dr.slots` has `dr.nslots` u64s.
        unsafe { ptr::write_bytes(dr.slots, 0, dr.nslots as usize) };
    }
}

/// # Safety
/// `d` must be a valid `SiftCDictC`.
pub(crate) unsafe fn cdict_release(d: *mut SiftCDictC) {
    if d.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `d`.
    let dr = unsafe { &mut *d };
    // SAFETY: pointers were allocated via host allocator.
    unsafe {
        host_free(dr.slots.cast());
        host_free(dr.sorted.cast());
    }
    dr.slots = ptr::null_mut();
    dr.sorted = ptr::null_mut();
    dr.nslots = 0;
    dr.finds = 0;
    dr.tests = 0;
    dr.n = 0;
    dr.nbytes = 0;
    dr.cap = DICT_MINCAP;
    // SAFETY: `dr.off` and `dr.bytes` are live host allocations.
    dr.off = unsafe { host_realloc(dr.off.cast(), (dr.cap as usize + 1) * 4) }.cast::<u32>();
    if !dr.off.is_null() {
        // SAFETY: `dr.off` has `DICT_MINCAP + 1` entries.
        unsafe { *dr.off = 0 };
    }
    dr.bytescap = 256;
    // SAFETY: reallocates `dr.bytes`.
    dr.bytes = unsafe { host_realloc(dr.bytes.cast(), dr.bytescap) }.cast::<u8>();
}

thread_local! {
    static LEAF_LABEL_BUF: RefCell<[u8; 256]> = const { RefCell::new([0u8; 256]) };
}

/// # Safety
/// `leaf` must be null or a valid `SiftColDef`.
pub unsafe extern "C" fn sift_cleaf_label(leaf: *const SiftColDef) -> *const c_char {
    if leaf.is_null() {
        return c"a sift_col column".as_ptr();
    }
    // SAFETY: caller guarantees valid `leaf`.
    let lr = unsafe { &*leaf };
    if lr.name.is_null() {
        return c"a sift_col column".as_ptr();
    }
    // SAFETY: `lr.name` and `lr.path` are valid C strings.
    let name = String::from_utf8_lossy(unsafe { cstr_bytes(lr.name) });
    // SAFETY: `lr.path` is valid C string when non-null.
    let path = String::from_utf8_lossy(unsafe { cstr_bytes(lr.path) });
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
    if d.is_null() {
        return u32::MAX;
    }
    // SAFETY: caller guarantees valid `d`.
    let dr = unsafe { &mut *d };
    let max_value = host_limit(c"string_bytes", SIFT_COL_MAX_VALUE as i64).max(0) as u64;
    let hint = "Leave the column out of the index, or index left(column, N) or a hash of it.";
    if u64::from(len) > max_value {
        // SAFETY: `dr.leaf` is null or valid `SiftColDef`.
        let label = String::from_utf8_lossy(unsafe { cstr_bytes(sift_cleaf_label(dr.leaf)) });
        let msg =
            format!("a value of {len} bytes does not fit {label} (at most {max_value} bytes)");
        // SAFETY: `err` is null or writable.
        unsafe { write_err(err, SiftStatus::ErrLimit, &msg, "", hint) };
        return u32::MAX;
    }
    // SAFETY: `dr` is valid.
    unsafe { cdict_ready(dr) };
    // SAFETY: caller guarantees `s` is readable for `len` bytes.
    let slice = unsafe { opt_slice(s.cast::<u8>(), len as usize) };
    let hash = cdict_hash(slice);
    // SAFETY: `dr.slots` is ready.
    let slot_ptr = unsafe { cdict_probe(dr, slice, hash) };
    // SAFETY: `slot_ptr` points inside `dr.slots`.
    let existing = unsafe { *slot_ptr } as u32;
    if existing != 0 {
        return existing - 1;
    }
    if (dr.nbytes as u64) + u64::from(len) > max_value {
        // SAFETY: `dr.leaf` is null or valid.
        let label = String::from_utf8_lossy(unsafe { cstr_bytes(sift_cleaf_label(dr.leaf)) });
        let msg = format!("the strings of one unit of {label} exceed {max_value} bytes");
        // SAFETY: `err` is null or writable.
        unsafe { write_err(err, SiftStatus::ErrLimit, &msg, "", hint) };
        return u32::MAX;
    }
    if dr.n == dr.cap {
        dr.cap *= 2;
        // SAFETY: reallocates `dr.off`.
        dr.off = unsafe { host_realloc(dr.off.cast(), (dr.cap as usize + 1) * 4) }.cast::<u32>();
    }
    if dr.nbytes + (len as usize) > dr.bytescap {
        dr.bytescap = (dr.bytescap * 2).max(dr.nbytes + (len as usize));
        // SAFETY: reallocates `dr.bytes`.
        dr.bytes = unsafe { host_realloc(dr.bytes.cast(), dr.bytescap) }.cast::<u8>();
    }
    if !dr.sorted.is_null() {
        // SAFETY: `dr.sorted` was allocated via host allocator.
        unsafe { host_free(dr.sorted.cast()) };
        dr.sorted = ptr::null_mut();
    }
    if !slice.is_empty() {
        // SAFETY: `dr.bytes` has room for `dr.nbytes + len`.
        unsafe { ptr::copy_nonoverlapping(slice.as_ptr(), dr.bytes.add(dr.nbytes), slice.len()) };
    }
    dr.nbytes += slice.len();
    // SAFETY: `dr.n + 1 <= dr.cap`.
    unsafe { *dr.off.add(dr.n as usize + 1) = dr.nbytes as u32 };
    // SAFETY: `slot_ptr` points inside `dr.slots`.
    unsafe { *slot_ptr = (u64::from(hash) << 32) | u64::from(dr.n + 1) };
    let code = dr.n;
    dr.n += 1;
    code
}

/// # Safety
/// `d` must be valid; `s` must be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdict_find(d: *mut SiftCDictC, s: *const c_char, len: u32) -> i64 {
    if d.is_null() {
        return -1;
    }
    // SAFETY: caller guarantees valid `d`.
    let dr = unsafe { &mut *d };
    if dr.n == 0 {
        return -1;
    }
    if !dr.look.is_null() {
        // SAFETY: `dr.look` is a valid stream lookup vtable.
        return unsafe { ((*dr.look).find)(dr.look, s, len) };
    }
    // SAFETY: caller guarantees `s` has `len` readable bytes.
    let slice = unsafe { opt_slice(s.cast::<u8>(), len as usize) };
    let threshold = if dr.built.is_some() {
        DICT_HASH_AFTER_SHARED
    } else {
        DICT_HASH_AFTER
    };
    if dr.slots.is_null() && dr.finds < threshold {
        dr.finds += 1;
        for c in 0..dr.n {
            // SAFETY: `c < dr.n`.
            if unsafe { cdict_slice(dr, c) } == slice {
                return i64::from(c);
            }
        }
        return -1;
    }
    // SAFETY: `dr` is valid.
    unsafe { cdict_ready(dr) };
    let hash = cdict_hash(slice);
    // SAFETY: `dr.slots` is ready.
    let slot = unsafe { *cdict_probe(dr, slice, hash) } as u32;
    i64::from(slot) - 1
}

/// # Safety
/// `a` and `b` must be readable for `alen` and `blen` bytes respectively.
/// # Safety
/// `mcxt` must be null or valid.
pub unsafe extern "C" fn sift_cdict_plain_begin(mcxt: *mut HostMemCtx, n: u32) -> *mut SiftCDictC {
    // SAFETY: `mcxt` is valid.
    let d_ptr = unsafe { sift_cdict_create(mcxt) };
    if d_ptr.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `d_ptr` was just allocated.
    let d = unsafe { &mut *d_ptr };
    // SAFETY: `d.off` was allocated by `sift_cdict_create`.
    unsafe { host_free(d.off.cast()) };
    d.n = n;
    d.cap = n.max(DICT_MINCAP);
    // SAFETY: allocates `(d.cap + 1) * 4` bytes in `mcxt`.
    d.off = unsafe { host_alloc(mcxt, (d.cap as usize + 1) * 4, 4, false) }.cast::<u32>();
    d_ptr
}

/// # Safety
/// `d` must be created by `sift_cdict_plain_begin`; `mcxt` must be valid.
pub unsafe extern "C" fn sift_cdict_plain_bytes(
    d: *mut SiftCDictC,
    mcxt: *mut HostMemCtx,
    room: u64,
) -> bool {
    if d.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `d` with `d.off` populated.
    let dr = unsafe { &mut *d };
    // SAFETY: `d.off` has `d.n + 1` entries.
    let o0 = unsafe { *dr.off };
    // SAFETY: `d.n` is valid index in `d.off`.
    let on = unsafe { *dr.off.add(dr.n as usize) };
    if o0 != 0 || u64::from(on) > room {
        return false;
    }
    dr.nbytes = on as usize;
    dr.bytescap = dr.nbytes.max(256);
    // SAFETY: `dr.bytes` was allocated by `sift_cdict_create`.
    unsafe { host_free(dr.bytes.cast()) };
    // SAFETY: allocates `dr.bytescap` bytes in `mcxt`.
    dr.bytes = unsafe { host_alloc(mcxt, dr.bytescap, 1, false) }.cast::<u8>();
    !dr.bytes.is_null()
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
