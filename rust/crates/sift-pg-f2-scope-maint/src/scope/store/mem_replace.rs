//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/mem.c`
//! - `src/col/f2/scope/replace.c`

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostRel;
use sift_host::SiftError;

use super::host_palloc;
use super::map_cells::CSiftStrCell;
use super::mem_repl_rt::{
    sift_f2b_hook_cfg_mem, sift_f2b_hook_keymap_bytes, sift_f2b_hook_keystore_word_codes,
    sift_f2b_hook_mem_code_lookup, sift_f2b_hook_mem_hold_open, sift_f2b_hook_mem_leaf,
    sift_f2b_hook_mem_log_cache, sift_f2b_hook_mem_open_init, sift_f2b_hook_mem_read_strs,
    sift_f2b_hook_mem_release_close, sift_f2b_hook_mem_slab_cell, sift_f2b_hook_owns_cell_info,
    sift_f2b_hook_sc_entity_owns,
};
use crate::host::{sift_keymap_transient_n, sift_member_hash_bytes};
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

/* ---- 1. mem.c ---- */

/// Replaces `sift_f2s_mem_leaf` (`src/col/f2/scope/mem.c`).
pub(crate) unsafe fn sift_f2s_mem_leaf(d: *const c_void) -> bool {
    unsafe { sift_f2b_hook_mem_leaf(d.cast()) }
}

/// Replaces `sift_f2s_mem_open` (`src/col/f2/scope/mem.c`).
pub(crate) unsafe fn sift_rs_f2b_mem_open(
    heap: *mut HostRel,
    index: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    sc: *const c_void,
    write: bool,
    out: &mut *mut CSiftF2Mem,
) -> Result<(), SiftError> {
    unsafe {
        let mut map = ptr::null_mut();
        let mut store_oid = 0u32;
        let mut ok = false;
        sift_f2b_hook_mem_open_init(
            heap,
            index,
            store.cast(),
            sc.cast(),
            write,
            &raw mut map,
            &raw mut store_oid,
            &mut ok,
        )?;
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
fn mem_hold_st(mem: *mut CSiftF2Mem) -> Result<(), SiftError> {
    let m = unsafe { &mut *mem };
    let prev = m.holds;
    m.holds = prev + 1;
    if prev == 0 {
        let mut store = ptr::null_mut();
        if let Err(e) = unsafe { sift_f2b_hook_mem_hold_open(m.store_oid, &mut store) } {
            m.holds = 0;
            return Err(e);
        }
        m.store = store;
    }
    Ok(())
}

#[inline]
fn mem_release_st(mem: *mut CSiftF2Mem) -> Result<(), SiftError> {
    let m = unsafe { &mut *mem };
    let next = m.holds - 1;
    m.holds = next;
    if next == 0 {
        let store = m.store;
        m.store = ptr::null_mut();
        return unsafe { sift_f2b_hook_mem_release_close(store) };
    }
    Ok(())
}

/// Replaces `sift_f2s_mem_hold` (`src/col/f2/scope/mem.c`).
pub(crate) fn sift_rs_f2b_mem_hold(mem: *mut CSiftF2Mem) -> Result<(), SiftError> {
    mem_hold_st(mem)
}

/// Replaces `sift_f2s_mem_release` (`src/col/f2/scope/mem.c`).
pub(crate) fn sift_rs_f2b_mem_release(mem: *mut CSiftF2Mem) -> Result<(), SiftError> {
    mem_release_st(mem)
}

/// Replaces `sift_f2s_mem_map` (`src/col/f2/scope/mem.c`).
pub(crate) unsafe fn sift_f2s_mem_map(
    mem: *const CSiftF2Mem,
) -> *mut sift_pg_base::abi::engine::CSiftKeyMap {
    if mem.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*mem).map }
    }
}

/// Replaces `sift_f2s_mem_transient` (`src/col/f2/scope/mem.c`).
pub(crate) unsafe fn sift_f2s_mem_transient(mem: *const CSiftF2Mem) -> bool {
    if mem.is_null() {
        false
    } else {
        unsafe { sift_keymap_transient_n((*mem).map) > 0 }
    }
}

pub(crate) use super::mem_repl_rt::sift_f2b_hook_mem_bytes_run as sift_rs_f2b_mem_bytes;

#[inline]
fn mem_code_st(
    mem: *const CSiftF2Mem,
    s: *const c_char,
    len: u32,
) -> Result<(bool, i64), SiftError> {
    let mut code = 0i64;
    let mut found = false;
    unsafe { sift_f2b_hook_mem_code_lookup(&*mem, s, len, &mut code, &mut found) }?;
    Ok((found, code))
}

/// Replaces `sift_f2s_mem_ints` (`src/col/f2/scope/mem.c`).
pub(crate) unsafe fn sift_rs_f2b_mem_ints(
    mem: *mut CSiftF2Mem,
    v: *const c_void,
    leaf: i32,
    at: *const u16,
    n: u32,
    nulls_out: &mut *const u8,
    codes_out: &mut *const i64,
) -> Result<(), SiftError> {
    unsafe {
        let count = n as usize;
        let alloc_n = count.max(1);
        let codes = host_palloc(alloc_n * size_of::<i64>(), true)? as *mut i64;
        let none = host_palloc(alloc_n, true)?;
        let mut stack_cells = [CSiftStrCell::default(); 256];
        let mut heap_cells: Vec<CSiftStrCell> = Vec::new();
        let cells: &mut [CSiftStrCell] = if alloc_n <= stack_cells.len() {
            &mut stack_cells[..alloc_n]
        } else {
            heap_cells.resize(alloc_n, CSiftStrCell::default());
            &mut heap_cells
        };
        sift_f2b_hook_mem_read_strs(v, leaf, at, n, cells.as_mut_ptr())?;
        mem_hold_st(mem)?;
        let use_cache = count > 2;
        let mut cache = [MemStrCache::default(); MEM_STR_CACHE_SIZE];
        let mut last_p: *const u8 = ptr::null();
        let mut last_len = 0u32;
        let mut last_code = 0i64;
        let mut last_has = false;
        let mut lookups = 0u32;
        let mut hits = 0u32;
        let loop_res = (|| -> Result<(), SiftError> {
            for (i, cell) in cells.iter().take(count).enumerate() {
                if cell.isnull {
                    *none.add(i) = 1;
                    continue;
                }
                let same_last = !last_p.is_null()
                    && last_len == cell.len
                    && sift_pg_base::guard::opt_slice(last_p, last_len as usize)
                        == sift_pg_base::guard::opt_slice(cell.p.cast::<u8>(), cell.len as usize);
                if same_last {
                    hits += 1;
                } else if use_cache {
                    let h = sift_member_hash_bytes(cell.p as *const c_char, cell.len);
                    let slot = &mut cache[(h as usize) & MEM_STR_CACHE_MASK];
                    let hit = !slot.p.is_null()
                        && slot.hash == h
                        && slot.len == cell.len
                        && sift_pg_base::guard::opt_slice(slot.p, slot.len as usize)
                            == sift_pg_base::guard::opt_slice(
                                cell.p.cast::<u8>(),
                                cell.len as usize,
                            );
                    if hit {
                        last_code = slot.code;
                        last_has = slot.has;
                        hits += 1;
                    } else {
                        let (has, code) = mem_code_st(mem, cell.p as *const c_char, cell.len)?;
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
                    last_p = cell.p.cast();
                    last_len = cell.len;
                } else {
                    let (has, code) = mem_code_st(mem, cell.p as *const c_char, cell.len)?;
                    last_has = has;
                    last_code = code;
                    last_p = cell.p.cast();
                    last_len = cell.len;
                    lookups += 1;
                }
                *codes.add(i) = last_code;
                *none.add(i) = u8::from(!last_has);
            }
            Ok(())
        })();
        sift_f2b_hook_mem_log_cache(n, lookups, hits);
        let rel_res = mem_release_st(mem);
        loop_res.and(rel_res)?;
        *nulls_out = none as *const u8;
        *codes_out = codes as *const i64;
        Ok(())
    }
}

fn translate_stored_st(
    sc: *const c_void,
    words: *const i64,
    nwords: u32,
    changed: &mut *mut i64,
    nchanged: &mut u32,
    limit: u32,
    all_stored: &mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let mem = sift_f2b_hook_cfg_mem(sc.cast());
        if mem.is_null() || nwords == 0 {
            *all_stored = true;
            return Ok(true);
        }
        let mut cap = 64u32;
        let mut n = 0u32;
        let mut m = host_palloc((cap as usize) * size_of::<i64>(), false)? as *mut i64;
        let mut matched = true;
        let mut ok = false;
        if let Err(e) = mem_hold_st(mem) {
            super::host_pfree(m as *mut u8);
            return Err(e);
        }
        let store = (*mem).store;
        let st = sift_f2b_hook_keystore_word_codes(
            store,
            words,
            nwords,
            &mut m,
            &mut n,
            &mut cap,
            &mut matched,
            limit,
            &mut ok,
        );
        let rel = mem_release_st(mem);
        if let Err(e) = st.and(rel) {
            super::host_pfree(m as *mut u8);
            return Err(e);
        }
        if !ok {
            super::host_pfree(m as *mut u8);
            return Ok(false);
        }
        if n > 1 {
            let sl = sift_pg_base::guard::opt_slice_mut(m, n as usize);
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
) -> Result<bool, SiftError> {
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
            sift_pg_base::guard::opt_slice(old_m, old_n)
        } else {
            &[][..]
        };
        let word_slice = sift_pg_base::guard::opt_slice(words, nwords as usize);
        let mut stack_hits = [0i64; 32];
        let mut n_stack = 0usize;
        let mut heap_hits: Vec<i64> = Vec::new();
        let limit_usize = limit as usize;

        for t in 0..nt {
            let code = -1 - i64::from(t);
            let mut len = 0u32;
            let mut s_ptr = ptr::null();
            sift_f2b_hook_keymap_bytes(map, code, &mut len, &mut s_ptr)?;
            let word = sift_member_hash_bytes(s_ptr, len) as i64;
            if word_slice.binary_search(&word).is_ok() {
                let cur_added = if heap_hits.is_empty() {
                    n_stack
                } else {
                    heap_hits.len()
                };
                if old_n + cur_added >= limit_usize {
                    super::host_pfree(old_m as *mut u8);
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
            return Ok(true);
        }

        let hits_mut: &mut [i64] = if heap_hits.is_empty() {
            &mut stack_hits[..n_stack]
        } else {
            &mut heap_hits
        };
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
            let new_m = host_palloc(combined.len().max(1) * size_of::<i64>(), false)? as *mut i64;
            super::host_pfree(old_m as *mut u8);
            sift_pg_base::guard::write_slice(new_m, combined.as_ref());
            *changed = new_m;
            *nchanged = combined.len() as u32;
            return Ok(true);
        };

        let new_m = host_palloc(total.max(1) * size_of::<i64>(), false)? as *mut i64;
        sift_pg_base::guard::write_slice(new_m, hits_mut.as_ref());
        if !old_slice.is_empty() {
            sift_pg_base::guard::copy_opt(
                old_slice.as_ptr(),
                new_m.add(hits_mut.len()),
                old_slice.len(),
            );
        }
        super::host_pfree(old_m as *mut u8);
        *changed = new_m;
        *nchanged = total as u32;
        Ok(true)
    }
}

/// Replaces `sift_f2s_mem_translate_stored` (`src/col/f2/scope/mem.c`).
pub(crate) fn sift_rs_f2b_mem_translate_stored(
    sc: *const c_void,
    words: *const i64,
    nwords: u32,
    changed: &mut *mut i64,
    nchanged: &mut u32,
    limit: u32,
    all_stored: &mut bool,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    *ok_out = translate_stored_st(sc, words, nwords, changed, nchanged, limit, all_stored)?;
    Ok(())
}

/// Replaces `sift_f2s_mem_translate_transient` (`src/col/f2/scope/mem.c`).
pub(crate) fn sift_rs_f2b_mem_translate_transient(
    sc: *const c_void,
    words: *const i64,
    nwords: u32,
    changed: &mut *mut i64,
    nchanged: &mut u32,
    limit: u32,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    *ok_out = translate_transient_st(sc, words, nwords, changed, nchanged, limit)?;
    Ok(())
}

/// Replaces `sift_f2s_mem_translate` (`src/col/f2/scope/mem.c`).
pub(crate) unsafe fn sift_rs_f2b_mem_translate(
    sc: *const c_void,
    changed: *mut *mut i64,
    nchanged: *mut u32,
    limit: u32,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let (mem, words, nwords) = (sift_f2b_hook_cfg_mem(sc.cast()), *changed, *nchanged);
        if mem.is_null() || nwords == 0 {
            *ok_out = true;
            return Ok(());
        }
        let mut m = ptr::null_mut();
        let mut n = 0u32;
        let mut all_stored = false;
        let ok = translate_stored_st(sc, words, nwords, &mut m, &mut n, limit, &mut all_stored)?
            && translate_transient_st(sc, words, nwords, &mut m, &mut n, limit)?;
        if ok {
            *changed = m;
            *nchanged = n;
        }
        *ok_out = ok;
        Ok(())
    }
}

/// Replaces `sift_f2s_mem_slab` (`src/col/f2/scope/mem.c`).
pub(crate) unsafe fn sift_rs_f2b_mem_slab(
    sc: *const c_void,
    rb: *const c_void,
    r: i32,
    member_out: &mut i64,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut is_null = false;
        let mut int_val = 0i64;
        let mut str_ptr = ptr::null();
        let mut str_len = 0u32;
        let mut mem = ptr::null_mut();
        sift_f2b_hook_mem_slab_cell(
            sc.cast(),
            rb.cast(),
            r,
            &mut is_null,
            &mut int_val,
            &mut str_ptr,
            &mut str_len,
            &mut mem,
        );
        if is_null {
            *ok_out = false;
            return Ok(());
        }
        if mem.is_null() {
            *member_out = int_val;
            *ok_out = true;
            return Ok(());
        }
        let (found, code) = mem_code_st(mem, str_ptr, str_len)?;
        *member_out = code;
        *ok_out = found;
        Ok(())
    }
}

/// Replaces `sift_f2_scope_owns_cell` (`src/col/f2/scope/mem.c`).
pub unsafe fn sift_rs_f2b_owns_cell(
    sc: *mut sift_abi::HostScope,
    cell: &CSiftF2ScopeCell,
    key: i64,
    owns_out: &mut bool,
) -> Result<(), SiftError> {
    let mut code = cell.i;
    let mut known = !cell.isnull;
    let mut mem = ptr::null_mut();
    unsafe { sift_f2b_hook_owns_cell_info(sc.cast(), &mut mem) };
    if known && !mem.is_null() {
        mem_hold_st(mem)?;
        let lu = mem_code_st(mem, cell.s, cell.len);
        let rel = mem_release_st(mem);
        let (found, c) = lu?;
        rel?;
        known = found;
        code = c;
    }
    let mut owns = false;
    if known {
        unsafe { sift_f2b_hook_sc_entity_owns(sc, code, key, &mut owns) }?;
    }
    *owns_out = owns;
    Ok(())
}
