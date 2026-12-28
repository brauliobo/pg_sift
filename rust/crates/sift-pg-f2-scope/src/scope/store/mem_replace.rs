//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/mem.c`
//! - `src/col/f2/scope/replace.c`

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::{ptr, slice};

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use super::map_cells::CSiftStrCell;
use super::{host_out, host_palloc};
use crate::scope::store::over::core::CSiftF2ScopeCell;

const MEM_STR_CACHE_SIZE: usize = 256;
const MEM_STR_CACHE_MASK: usize = MEM_STR_CACHE_SIZE - 1;

/// Exact C ABI layout of `SiftF2Mem` (32 bytes, opaque outside `mem.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2Mem {
    pub map: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub store_oid: u32,
    pub pad0: u32,
    pub store: *mut c_void,
    pub holds: i32,
    pub pad1: u32,
}

#[derive(Copy, Clone)]
struct MemStrCache {
    p: *const u8,
    len: u32,
    hash: u64,
    code: i64,
    has: bool,
}

impl Default for MemStrCache {
    fn default() -> Self {
        Self {
            p: ptr::null(),
            len: 0,
            hash: 0,
            code: 0,
            has: false,
        }
    }
}

use crate::host::sift_keymap_transient_n;
use crate::host::sift_member_hash_bytes;

use super::mem_repl_rt::{
    SiftF2bHookMemOpenInitArgs, SiftF2bHookMemSlabCellArgs, sift_f2b_hook_cfg_mem,
    sift_f2b_hook_keymap_bytes, sift_f2b_hook_keystore_word_codes, sift_f2b_hook_mem_code_lookup,
    sift_f2b_hook_mem_hold_open, sift_f2b_hook_mem_leaf, sift_f2b_hook_mem_log_cache,
    sift_f2b_hook_mem_open_init, sift_f2b_hook_mem_read_strs, sift_f2b_hook_mem_release_close,
    sift_f2b_hook_mem_slab_cell, sift_f2b_hook_owns_cell_info, sift_f2b_hook_sc_entity_owns,
};

/* ---- 1. mem.c ---- */

/// Replaces `sift_f2s_mem_leaf` (`src/col/f2/scope/mem.c`).
///
/// # Safety
/// `d` must be a valid `SiftColDef` pointer.
pub(crate) unsafe fn sift_f2s_mem_leaf(d: *const c_void) -> bool {
    // SAFETY: inspects column definition flags (infallible).
    unsafe { sift_f2b_hook_mem_leaf(d.cast()) }
}

/// Replaces `sift_f2s_mem_open` (`src/col/f2/scope/mem.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_mem_open(
    heap: *mut HostRel,
    index: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    sc: *const c_void,
    write: bool,
    out: &mut *mut CSiftF2Mem,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut map = ptr::null_mut();
        let mut store_oid = 0u32;
        let (map_out, oid_out) = (&raw mut map, &raw mut store_oid);
        let ok: bool = host_out(|ok, eb| {
            sift_f2b_hook_mem_open_init(SiftF2bHookMemOpenInitArgs {
                heap,
                index,
                store_ptr: store.cast(),
                sc_ptr: sc.cast(),
                write,
                map: map_out,
                oid: oid_out,
                ok,
                err: eb,
            })
        })?;
        if !ok {
            *out = ptr::null_mut();
            return Ok(());
        }
        let mem = host_palloc(size_of::<CSiftF2Mem>(), false)? as *mut CSiftF2Mem;

        *mem = CSiftF2Mem {
            map,
            store_oid,
            pad0: 0,
            store: ptr::null_mut(),
            holds: 0,
            pad1: 0,
        };
        *out = mem;

        Ok(())
    }
}

#[inline]
fn palloc_st(bytes: usize, zero: bool, err: &mut SiftErrBuf) -> Result<*mut c_void, SiftStatus> {
    match host_palloc(bytes, zero) {
        Ok(p) => Ok(p),
        Err(e) => {
            // SAFETY: `err` is non-null and writable.
            e.write_to_buf(&mut *err);

            Err(e.status())
        }
    }
}

#[inline]
fn mem_hold_st(mem: *mut CSiftF2Mem, err: &mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `mem` is valid.
    let m = unsafe { &mut *mem };
    let prev = m.holds;
    m.holds = prev + 1;
    if prev == 0 {
        let mut store = ptr::null_mut();
        // SAFETY: opens and refreshes keystore directly into caller `err` (zero `SiftErrBuf` copy).
        let st = unsafe { sift_f2b_hook_mem_hold_open(m.store_oid, &mut store, err) };
        if st != SiftStatus::Ok {
            m.holds = 0;
            return st;
        }
        m.store = store;
    }
    SiftStatus::Ok
}

#[inline]
fn mem_release_st(mem: *mut CSiftF2Mem, err: &mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `mem` is valid.
    let m = unsafe { &mut *mem };
    let next = m.holds - 1;
    m.holds = next;
    if next == 0 {
        let store = m.store;
        m.store = ptr::null_mut();
        // SAFETY: closes keystore directly into caller `err` (zero `SiftErrBuf` copy).
        return unsafe { sift_f2b_hook_mem_release_close(store, err) };
    }
    SiftStatus::Ok
}

/// Replaces `sift_f2s_mem_hold` (`src/col/f2/scope/mem.c`).
///
/// # Safety
/// `mem` and `err` must be valid pointers.
pub(crate) fn sift_rs_f2b_mem_hold(mem: *mut CSiftF2Mem, err: &mut SiftErrBuf) -> SiftStatus {
    mem_hold_st(mem, err)
}

/// Replaces `sift_f2s_mem_release` (`src/col/f2/scope/mem.c`).
///
/// # Safety
/// `mem` and `err` must be valid pointers.
pub(crate) fn sift_rs_f2b_mem_release(mem: *mut CSiftF2Mem, err: &mut SiftErrBuf) -> SiftStatus {
    mem_release_st(mem, err)
}

/// Replaces `sift_f2s_mem_map` (`src/col/f2/scope/mem.c`).
///
/// # Safety
/// `mem` may be null or a valid `SiftF2Mem` pointer.
pub(crate) unsafe fn sift_f2s_mem_map(
    mem: *const CSiftF2Mem,
) -> *mut sift_pg_base::abi::engine::CSiftKeyMap {
    if mem.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `mem` is non-null.
        unsafe { (*mem).map }
    }
}

/// Replaces `sift_f2s_mem_transient` (`src/col/f2/scope/mem.c`).
///
/// # Safety
/// `mem` may be null or a valid `SiftF2Mem` pointer.
pub(crate) unsafe fn sift_f2s_mem_transient(mem: *const CSiftF2Mem) -> bool {
    if mem.is_null() {
        false
    } else {
        // SAFETY: `mem->map` is valid.
        unsafe { sift_keymap_transient_n((*mem).map) > 0 }
    }
}

pub(crate) use super::mem_repl_rt::sift_f2b_hook_mem_bytes_run as sift_rs_f2b_mem_bytes;

#[inline]
fn mem_code_st(
    mem: *const CSiftF2Mem,
    s: *const c_char,
    len: u32,
    err: &mut SiftErrBuf,
) -> Result<(bool, i64), SiftStatus> {
    let mut code = 0i64;
    let mut found = false;
    // SAFETY: queries keystore and keymap for string code using caller `err`.
    crate::check_status(unsafe {
        sift_f2b_hook_mem_code_lookup(&*mem, s, len, &mut code, &mut found, err)
    })?;
    Ok((found, code))
}

pub(crate) struct SiftRsF2bMemIntsArgs<'a0, 'a1, 'a2> {
    pub(crate) mem: *mut CSiftF2Mem,
    pub(crate) v: *const c_void,
    pub(crate) leaf: i32,
    pub(crate) at: *const u16,
    pub(crate) n: u32,
    pub(crate) nulls_out: &'a0 mut *const u8,
    pub(crate) codes_out: &'a1 mut *const i64,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
/// Replaces `sift_f2s_mem_ints` (`src/col/f2/scope/mem.c`).
///
/// # Safety
/// All pointers must be valid (`at` may be null).
pub(crate) unsafe fn sift_rs_f2b_mem_ints(
    SiftRsF2bMemIntsArgs {
        mem,
        v,
        leaf,
        at,
        n,
        nulls_out,
        codes_out,
        err,
    }: SiftRsF2bMemIntsArgs<'_, '_, '_>,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let count = n as usize;
        let alloc_n = count.max(1);
        let codes = match palloc_st(alloc_n * size_of::<i64>(), true, err) {
            Ok(p) => p as *mut i64,
            Err(st) => return st,
        };
        let none = match palloc_st(alloc_n, true, err) {
            Ok(p) => p as *mut u8,
            Err(st) => return st,
        };
        let mut stack_cells = [CSiftStrCell::default(); 256];
        let mut heap_cells: Vec<CSiftStrCell> = Vec::new();
        let cells: &mut [CSiftStrCell] = if alloc_n <= stack_cells.len() {
            &mut stack_cells[..alloc_n]
        } else {
            heap_cells.resize(alloc_n, CSiftStrCell::default());
            &mut heap_cells
        };
        crate::try_status!(sift_f2b_hook_mem_read_strs(
            v,
            leaf,
            at,
            n,
            cells.as_mut_ptr(),
            err
        ));
        crate::try_status!(mem_hold_st(mem, err));
        let use_cache = count > 2;
        let mut cache = [MemStrCache::default(); MEM_STR_CACHE_SIZE];
        let mut last_p: *const u8 = ptr::null();
        let mut last_len = 0u32;
        let mut last_code = 0i64;
        let mut last_has = false;
        let mut lookups = 0u32;
        let mut hits = 0u32;
        let mut loop_st = SiftStatus::Ok;
        for (i, cell) in cells.iter().take(count).enumerate() {
            if cell.isnull {
                *none.add(i) = 1;
                continue;
            }
            let same_last = if !last_p.is_null() && last_len == cell.len {
                slice::from_raw_parts(last_p, last_len as usize)
                    == slice::from_raw_parts(cell.p.cast::<u8>(), cell.len as usize)
            } else {
                false
            };
            if same_last {
                hits += 1;
            } else if use_cache {
                let h = sift_member_hash_bytes(cell.p as *const c_char, cell.len);
                let slot = &mut cache[(h as usize) & MEM_STR_CACHE_MASK];
                let hit = if !slot.p.is_null() && slot.hash == h && slot.len == cell.len {
                    slice::from_raw_parts(slot.p, slot.len as usize)
                        == slice::from_raw_parts(cell.p.cast::<u8>(), cell.len as usize)
                } else {
                    false
                };
                if hit {
                    last_code = slot.code;
                    last_has = slot.has;
                    hits += 1;
                } else {
                    match mem_code_st(mem, cell.p as *const c_char, cell.len, err) {
                        Ok((has, code)) => {
                            last_has = has;
                            last_code = code;
                            *slot = MemStrCache {
                                p: cell.p.cast(),
                                len: cell.len,
                                hash: h,
                                code,
                                has,
                            };
                            lookups += 1;
                        }
                        Err(e) => {
                            loop_st = e;
                            break;
                        }
                    }
                }
                last_p = cell.p.cast();
                last_len = cell.len;
            } else {
                match mem_code_st(mem, cell.p as *const c_char, cell.len, err) {
                    Ok((has, code)) => {
                        last_has = has;
                        last_code = code;
                        last_p = cell.p.cast();
                        last_len = cell.len;
                        lookups += 1;
                    }
                    Err(e) => {
                        loop_st = e;
                        break;
                    }
                }
            }

            *codes.add(i) = last_code;
            *none.add(i) = u8::from(!last_has);
        }
        sift_f2b_hook_mem_log_cache(n, lookups, hits);
        let rel_st = if loop_st == SiftStatus::Ok {
            mem_release_st(mem, err)
        } else {
            let mut ignored = SiftErrBuf::default();
            let _ = mem_release_st(mem, &mut ignored);
            loop_st
        };
        crate::try_status!(loop_st);
        crate::try_status!(rel_st);
        {
            *nulls_out = none as *const u8;
            *codes_out = codes as *const i64;
        }
        SiftStatus::Ok
    }
}

struct TranslateStoredStArgs<'a0, 'a1, 'a2, 'a3> {
    sc: *const c_void,
    words: *const i64,
    nwords: u32,
    changed: &'a0 mut *mut i64,
    nchanged: &'a1 mut u32,
    limit: u32,
    all_stored: &'a2 mut bool,
    err: &'a3 mut SiftErrBuf,
}
fn translate_stored_st(
    TranslateStoredStArgs {
        sc,
        words,
        nwords,
        changed,
        nchanged,
        limit,
        all_stored,
        err,
    }: TranslateStoredStArgs<'_, '_, '_, '_>,
) -> Result<bool, SiftStatus> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mem = sift_f2b_hook_cfg_mem(sc.cast());
        if mem.is_null() || nwords == 0 {
            *all_stored = true;
            return Ok(true);
        }
        let mut cap = 64u32;
        let mut n = 0u32;
        let mut m = palloc_st((cap as usize) * size_of::<i64>(), false, err)? as *mut i64;
        let mut matched = true;
        let mut ok = false;
        let hst = mem_hold_st(mem, err);
        if hst != SiftStatus::Ok {
            super::host_pfree(m as *mut c_void);
            return Err(hst);
        }
        let store = (*mem).store;
        let st = sift_f2b_hook_keystore_word_codes(
            crate::scope::store::pg::delta_keys::SiftPgKeystoreWordCodesArgs {
                st_p: store,
                w: words,
                nw: nwords,
                m: &mut m,
                n: &mut n,
                cap: &mut cap,
                mt: &mut matched,
                lim: limit,
                ok: &mut ok,
                err,
            },
        );
        if st != SiftStatus::Ok {
            let mut ignored = SiftErrBuf::default();
            let _ = mem_release_st(mem, &mut ignored);
            super::host_pfree(m as *mut c_void);
            return Err(st);
        }
        let rel = mem_release_st(mem, err);
        if rel != SiftStatus::Ok {
            super::host_pfree(m as *mut c_void);
            return Err(rel);
        }
        if !ok {
            super::host_pfree(m as *mut c_void);
            return Ok(false);
        }
        if n > 1 {
            let sl = slice::from_raw_parts_mut(m, n as usize);
            sl.sort_unstable();
            let mut u = 0usize;
            for i in 0..sl.len() {
                if u == 0 || sl[u - 1] != sl[i] {
                    sl[u] = sl[i];
                    u += 1;
                }
            }
            n = u as u32;
        }
        #[cfg(feature = "testing")]
        {
            let test_bits = sift_pg_col::test::gucs::sift_test_member_hash_bits
                .load(core::sync::atomic::Ordering::Relaxed);
            if test_bits > 0 {
                matched = false;
            }
        }

        *changed = m;
        *nchanged = n;
        *all_stored = matched;

        Ok(true)
    }
}

fn translate_transient_st(
    sc: *const c_void,
    words: *const i64,
    nwords: u32,
    changed: *mut *mut i64,
    nchanged: &mut u32,
    limit: u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mem = sift_f2b_hook_cfg_mem(sc.cast());
        if mem.is_null() || nwords == 0 {
            return Ok(true);
        }
        let map = (*mem).map;
        let nt = sift_keymap_transient_n(map);
        if nt == 0 {
            return Ok(true);
        }
        let (old_m, old_n) = (*changed, *nchanged as usize);
        let old_slice = if !old_m.is_null() && old_n > 0 {
            slice::from_raw_parts(old_m, old_n)
        } else {
            &[][..]
        };
        let word_slice = slice::from_raw_parts(words, nwords as usize);
        let mut stack_hits = [0i64; 32];
        let mut n_stack = 0usize;
        let mut heap_hits: Vec<i64> = Vec::new();
        let limit_usize = limit as usize;

        for t in 0..nt {
            let code = -1 - i64::from(t);
            let mut len = 0u32;
            let mut s_ptr = ptr::null();
            crate::check_status(sift_f2b_hook_keymap_bytes(
                map, code, &mut len, &mut s_ptr, &mut *err,
            ))?;
            let word = sift_member_hash_bytes(s_ptr, len) as i64;
            if word_slice.binary_search(&word).is_ok() {
                let cur_added = if heap_hits.is_empty() {
                    n_stack
                } else {
                    heap_hits.len()
                };
                if old_n + cur_added >= limit_usize {
                    super::host_pfree(old_m as *mut c_void);
                    return Ok(false);
                }
                if heap_hits.is_empty() && n_stack < stack_hits.len() {
                    stack_hits[n_stack] = code;
                    n_stack += 1;
                } else {
                    if heap_hits.is_empty() {
                        heap_hits.reserve(n_stack + 16);
                        heap_hits.extend_from_slice(&stack_hits[..n_stack]);
                    }
                    heap_hits.push(code);
                }
            }
        }

        let n_hits = if heap_hits.is_empty() {
            n_stack
        } else {
            heap_hits.len()
        };
        if n_hits == 0 {
            // Fast path: zero transient keys matched; existing `old_m` is already sorted & deduped.
            return Ok(true);
        }

        let hits_mut: &mut [i64] = if heap_hits.is_empty() {
            &mut stack_hits[..n_stack]
        } else {
            &mut heap_hits
        };
        // `hits_mut` was collected in strictly descending order (-1, -2, ...); reverse to ascending.
        hits_mut.reverse();

        let fast_sorted = old_slice.is_empty() || old_slice[0] >= 0;
        let total = if fast_sorted {
            hits_mut.len() + old_slice.len()
        } else {
            let mut combined = Vec::with_capacity(hits_mut.len() + old_slice.len());
            combined.extend_from_slice(old_slice);
            combined.extend_from_slice(hits_mut);
            combined.sort_unstable();
            combined.dedup();
            let new_m =
                palloc_st(combined.len().max(1) * size_of::<i64>(), false, &mut *err)? as *mut i64;

            super::host_pfree(old_m as *mut c_void);
            sift_pg_base::guard::write_slice(new_m, combined.as_ref());
            *changed = new_m;
            *nchanged = combined.len() as u32;

            return Ok(true);
        };

        let new_m = palloc_st(total.max(1) * size_of::<i64>(), false, &mut *err)? as *mut i64;

        sift_pg_base::guard::write_slice(new_m, hits_mut.as_ref());
        if !old_slice.is_empty() {
            ptr::copy_nonoverlapping(
                old_slice.as_ptr(),
                new_m.add(hits_mut.len()),
                old_slice.len(),
            );
        }
        super::host_pfree(old_m as *mut c_void);
        *changed = new_m;
        *nchanged = total as u32;

        Ok(true)
    }
}

pub(crate) struct SiftRsF2bMemTranslateStoredArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) sc: *const c_void,
    pub(crate) words: *const i64,
    pub(crate) nwords: u32,
    pub(crate) changed: &'a0 mut *mut i64,
    pub(crate) nchanged: &'a1 mut u32,
    pub(crate) limit: u32,
    pub(crate) all_stored: &'a2 mut bool,
    pub(crate) ok_out: &'a3 mut bool,
    pub(crate) err: &'a4 mut SiftErrBuf,
}
/// Replaces `sift_f2s_mem_translate_stored` (`src/col/f2/scope/mem.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) fn sift_rs_f2b_mem_translate_stored(
    SiftRsF2bMemTranslateStoredArgs {
        sc,
        words,
        nwords,
        changed,
        nchanged,
        limit,
        all_stored,
        ok_out,
        err,
    }: SiftRsF2bMemTranslateStoredArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
    match translate_stored_st(TranslateStoredStArgs {
        sc,
        words,
        nwords,
        changed,
        nchanged: &mut *(nchanged),
        limit,
        all_stored,
        err,
    }) {
        Ok(ok) => {
            *ok_out = ok;
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) struct SiftRsF2bMemTranslateTransientArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) sc: *const c_void,
    pub(crate) words: *const i64,
    pub(crate) nwords: u32,
    pub(crate) changed: &'a0 mut *mut i64,
    pub(crate) nchanged: &'a1 mut u32,
    pub(crate) limit: u32,
    pub(crate) ok_out: &'a2 mut bool,
    pub(crate) err: &'a3 mut SiftErrBuf,
}
/// Replaces `sift_f2s_mem_translate_transient` (`src/col/f2/scope/mem.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) fn sift_rs_f2b_mem_translate_transient(
    SiftRsF2bMemTranslateTransientArgs {
        sc,
        words,
        nwords,
        changed,
        nchanged,
        limit,
        ok_out,
        err,
    }: SiftRsF2bMemTranslateTransientArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    match translate_transient_st(sc, words, nwords, changed, &mut *(nchanged), limit, err) {
        Ok(ok) => {
            *ok_out = ok;
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// Replaces `sift_f2s_mem_translate` (`src/col/f2/scope/mem.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_mem_translate(
    sc: *const c_void,
    changed: *mut *mut i64,
    nchanged: *mut u32,
    limit: u32,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (mem, words, nwords) = (sift_f2b_hook_cfg_mem(sc.cast()), *changed, *nchanged);
        if mem.is_null() || nwords == 0 {
            *ok_out = true;
            return SiftStatus::Ok;
        }
        let mut m = ptr::null_mut();
        let mut n = 0u32;
        let mut all_stored = false;
        let ok1 = match translate_stored_st(TranslateStoredStArgs {
            sc,
            words,
            nwords,
            changed: &mut m,
            nchanged: &mut n,
            limit,
            all_stored: &mut all_stored,
            err,
        }) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let ok = if ok1 {
            match translate_transient_st(sc, words, nwords, &mut m, &mut n, limit, err) {
                Ok(v) => v,
                Err(st) => return st,
            }
        } else {
            false
        };
        if ok {
            *changed = m;
            *nchanged = n;
        }
        *ok_out = ok;
        SiftStatus::Ok
    }
}

/// Replaces `sift_f2s_mem_slab` (`src/col/f2/scope/mem.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_mem_slab(
    sc: *const c_void,
    rb: *const c_void,
    r: i32,
    member_out: &mut i64,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut is_null = false;
        let mut int_val = 0i64;
        let mut str_ptr = ptr::null();
        let mut str_len = 0u32;
        let mut mem = ptr::null_mut();

        sift_f2b_hook_mem_slab_cell(SiftF2bHookMemSlabCellArgs {
            sc_ptr: sc.cast(),
            rb_ptr: rb.cast(),
            r,
            nl: &mut is_null,
            iv: &mut int_val,
            sp: &mut str_ptr,
            sl: &mut str_len,
            mem: &mut mem,
        });

        if is_null {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        if mem.is_null() {
            *member_out = int_val;
            *ok_out = true;

            return SiftStatus::Ok;
        }
        let (found, code) =
            sift_pg_base::try_status!(value, mem_code_st(mem, str_ptr, str_len, err));

        *member_out = code;
        *ok_out = found;

        SiftStatus::Ok
    }
}

/// Replaces `sift_f2_scope_owns_cell` (`src/col/f2/scope/mem.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_owns_cell(
    sc: *mut sift_abi::HostScope,
    cell: &CSiftF2ScopeCell,
    key: i64,
    owns_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut code = cell.i;
    let mut known = !cell.isnull;
    let mut mem = ptr::null_mut();
    // SAFETY: reads `p->sc->mem`.
    unsafe { sift_f2b_hook_owns_cell_info(sc.cast(), &mut mem) };
    if known && !mem.is_null() {
        crate::try_status!(mem_hold_st(mem, err));
        let lu = mem_code_st(mem, cell.s, cell.len, err);
        if let Err(st) = lu {
            let mut ignored = SiftErrBuf::default();
            let _ = mem_release_st(mem, &mut ignored);
            return st;
        }
        crate::try_status!(mem_release_st(mem, err));
        let (found, c) = lu.unwrap_or((false, 0));
        known = found;
        code = c;
    }
    let mut owns = false;
    if known {
        // SAFETY: calls `sc->entity.owns` directly into caller `err`.
        crate::try_status!(unsafe { sift_f2b_hook_sc_entity_owns(sc, code, key, &mut owns, err) });
    }
    *owns_out = owns;
    SiftStatus::Ok
}
