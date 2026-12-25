//! PostgreSQL text search stemmer adapter, LRU stem memo cache, and test synonym
//! dictionary matching (`bm25_ts.c` cutover).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_TERM_BYTES;
use sift_host::SiftError;

use crate::bm25_engine::analyze::sift_analyze_stemmer;
use crate::guard::{host_try, opt_slice, opt_slice_mut};
use crate::r3_bm25_ffi::pg_a::host_a::{
    Bm25aLexRes, bm25a_palloc_try, bm25a_ts_cache_room, bm25a_ts_cache_tick,
    bm25a_ts_config_lenmap_try, bm25a_ts_dict_count_try, bm25a_ts_dict_lexize_try,
    bm25a_ts_regconfig_oid_try, bm25a_ts_register_hooks,
};
use crate::r3_bm25_ffi::pg_a::{pg_call, pg_ereport};

const SIFT_STEM_TS: u32 = 2;
const TS_ASCIIWORD: c_int = 1;
const TS_WORD: c_int = 2;
const TS_NUMWORD: c_int = 3;
const LEX_OK: c_int = 1;
const LEX_STOP: c_int = -1;
const LEX_UNKNOWN: c_int = 0;
const MEMO_MAX_BYTES: usize = 8 * 1024 * 1024;
const ERR_INVALID_PARAM: c_int = 2;

struct MemoSlot {
    cfg: u32,
    epoch_gen: u64,
    tick: u64,
    map: HashMap<Box<[u8]>, Option<Box<[u8]>>>,
    bytes: usize,
}

#[derive(Default)]
struct TsMemoCache {
    slots: Vec<MemoSlot>,
    cached_name: String,
    cached_oid: u32,
    cached_gen: u64,
}

impl TsMemoCache {
    fn total_bytes(&self) -> usize {
        self.slots.iter().map(|s| s.bytes + 256).sum()
    }

    fn oldest_tick(&self) -> u64 {
        self.slots.first().map_or(u64::MAX, |s| s.tick)
    }

    fn evict_one(&mut self) -> bool {
        if self.slots.is_empty() {
            return false;
        }
        self.slots.remove(0);
        true
    }

    fn touch_or_create(&mut self, cfg: u32, epoch_gen: u64, tick: u64) -> Option<usize> {
        if let Some(pos) = self.slots.iter().position(|s| s.cfg == cfg) {
            let mut slot = self.slots.remove(pos);
            if slot.epoch_gen != epoch_gen {
                slot.map.clear();
                slot.bytes = 0;
                slot.epoch_gen = epoch_gen;
            }
            slot.tick = tick;
            self.slots.push(slot);
            return Some(self.slots.len() - 1);
        }
        if !unsafe { bm25a_ts_cache_room(96 * 1024) } {
            return None;
        }
        self.slots.push(MemoSlot {
            cfg,
            epoch_gen,
            tick,
            map: HashMap::new(),
            bytes: 0,
        });
        Some(self.slots.len() - 1)
    }
}

static MEMO_REG: AtomicBool = AtomicBool::new(false);
static MEMO_GEN: AtomicU64 = AtomicU64::new(1);
static TS_CACHE: LazyLock<Mutex<TsMemoCache>> =
    LazyLock::new(|| Mutex::new(TsMemoCache::default()));

unsafe extern "C" fn ts_memo_invalidate(_arg: u64, _cacheid: c_int, _hashvalue: u32) {
    MEMO_GEN.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn ts_slots_oldest(_ctx: *mut c_void) -> u64 {
    TS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .oldest_tick()
}

unsafe extern "C" fn ts_slots_evict_one(_ctx: *mut c_void) -> bool {
    TS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .evict_one()
}

unsafe extern "C" fn ts_slots_bytes(_ctx: *mut c_void) -> usize {
    TS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .total_bytes()
}

fn ensure_memo_init() {
    if !MEMO_REG.swap(true, Ordering::AcqRel) {
        unsafe {
            bm25a_ts_register_hooks(
                ts_memo_invalidate,
                ts_slots_oldest,
                ts_slots_evict_one,
                ts_slots_bytes,
            );
        }
    }
}

fn ts_config_oid(name: &str) -> Result<u32, SiftError> {
    ensure_memo_init();
    let cur_gen = MEMO_GEN.load(Ordering::Relaxed);
    {
        let c = TS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if c.cached_gen == cur_gen && c.cached_name == name {
            return Ok(c.cached_oid);
        }
    }
    let qualified = if !name.contains('.') && !name.starts_with('"') {
        format!("pg_catalog.{name}")
    } else {
        name.to_owned()
    };
    let q_c = std::ffi::CString::new(qualified).map_err(|_| SiftError::InvalidParam {
        msg: format!("unknown sift stemmer \"{name}\""),
    })?;
    let mut oid = 0u32;
    let mut found = false;
    host_try(|eb| unsafe { bm25a_ts_regconfig_oid_try(q_c.as_ptr(), &mut oid, &mut found, eb) })?;
    if !found {
        return Err(pg_ereport(
            ERR_INVALID_PARAM,
            &format!("unknown sift stemmer \"{name}\""),
            None,
            Some(
                "Valid stemmers are \"en\", \"none\" and the names of text search configurations (with their schema unless they are in pg_catalog).",
            ),
        ));
    }
    let mut c = TS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    c.cached_oid = oid;
    c.cached_gen = cur_gen;
    c.cached_name.clear();
    c.cached_name.push_str(name);
    Ok(oid)
}

fn classify_word(word: &[u8]) -> Option<c_int> {
    let mut digit = false;
    let mut alpha = false;
    let mut ascii = true;
    for &b in word {
        if b.is_ascii_digit() {
            digit = true;
        } else {
            alpha = true;
        }
        ascii &= b < 0x80;
    }
    if !alpha {
        return None;
    }
    Some(if digit {
        TS_NUMWORD
    } else if ascii {
        TS_ASCIIWORD
    } else {
        TS_WORD
    })
}

fn lexize_pg(cfg: u32, tok_type: c_int, input: &[u8]) -> Result<(c_int, Vec<u8>), SiftError> {
    let mut ndicts = 0;
    host_try(|eb| unsafe { bm25a_ts_dict_count_try(cfg, tok_type, &mut ndicts, eb) })?;
    if ndicts <= 0 {
        return Ok((LEX_UNKNOWN, Vec::new()));
    }
    let mut cur: Vec<u8> = input.to_vec();
    let mut buf = [0u8; SIFT_MAX_TERM_BYTES * 2 + 64];
    for d in 0..ndicts {
        let mut res = Bm25aLexRes::default();
        host_try(|eb| unsafe {
            bm25a_ts_dict_lexize_try(
                cfg,
                tok_type,
                d,
                cur.as_ptr(),
                cur.len() as c_int,
                buf.as_mut_ptr(),
                buf.len() as c_int,
                &mut res,
                eb,
            )
        })?;
        match res.status {
            0 => continue,
            1 => return Ok((LEX_STOP, Vec::new())),
            2 => {
                cur.clear();
                cur.extend_from_slice(&buf[..(res.len.max(0) as usize).min(buf.len())]);
                continue;
            }
            3 => {
                let n = (res.len.max(0) as usize).min(buf.len());
                return Ok((LEX_OK, buf[..n].to_vec()));
            }
            _ => return Ok((LEX_UNKNOWN, Vec::new())),
        }
    }
    Ok((LEX_UNKNOWN, Vec::new()))
}

fn stem_uncached(cfg: u32, word: &mut [u8]) -> Result<c_int, SiftError> {
    let Some(tok_type) = classify_word(word) else {
        return Ok(word.len() as c_int);
    };
    let mut lenmap = 0;
    host_try(|eb| unsafe { bm25a_ts_config_lenmap_try(cfg, &mut lenmap, eb) })?;
    if lenmap <= tok_type {
        return Ok(LEX_UNKNOWN);
    }
    let (rc, out) = lexize_pg(cfg, tok_type, word)?;
    if rc != LEX_OK {
        return Ok(rc);
    }
    if out.len() > SIFT_MAX_TERM_BYTES || out.len() > word.len().max(SIFT_MAX_TERM_BYTES) {
        Ok(word.len() as c_int)
    } else {
        // Note: `word` buffer from caller is always at least `SIFT_MAX_TERM_BYTES` bytes in `bm25_engine`.
        Ok(out.len() as c_int)
    }
}

fn ts_stem_impl(cfg: u32, w: *mut c_char, n: c_int) -> Result<c_int, SiftError> {
    ensure_memo_init();
    let len = n.max(0) as usize;
    let in_bytes = unsafe { opt_slice(w.cast::<u8>(), len) }.to_vec();
    let cur_gen = MEMO_GEN.load(Ordering::Relaxed);
    let tick = unsafe { bm25a_ts_cache_tick() };
    {
        let mut cache = TS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(idx) = cache.touch_or_create(cfg, cur_gen, tick) {
            if let Some(hit) = cache.slots[idx].map.get(in_bytes.as_slice()) {
                return match hit {
                    None => Ok(LEX_STOP),
                    Some(stemmed) => {
                        let dst = unsafe { opt_slice_mut(w.cast::<u8>(), stemmed.len()) };
                        dst.copy_from_slice(stemmed);
                        Ok(stemmed.len() as c_int)
                    }
                };
            }
        }
    }

    let Some(tok_type) = classify_word(&in_bytes) else {
        return Ok(n);
    };
    let mut lenmap = 0;
    host_try(|eb| unsafe { bm25a_ts_config_lenmap_try(cfg, &mut lenmap, eb) })?;
    let (rc, out) = if lenmap <= tok_type {
        (LEX_UNKNOWN, Vec::new())
    } else {
        lexize_pg(cfg, tok_type, &in_bytes)?
    };

    let (ret_len, store_val): (c_int, Option<Option<Box<[u8]>>>) = if rc != LEX_OK {
        (
            rc,
            if rc < 0 {
                Some(None)
            } else {
                Some(Some(Vec::new().into_boxed_slice()))
            },
        )
    } else if out.len() > SIFT_MAX_TERM_BYTES {
        (n, Some(Some(in_bytes.as_slice().into())))
    } else {
        let dst = unsafe { opt_slice_mut(w.cast::<u8>(), out.len()) };
        dst.copy_from_slice(&out);
        (out.len() as c_int, Some(Some(out.into_boxed_slice())))
    };

    if let Some(entry_val) = store_val {
        let mut cache = TS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let tick2 = unsafe { bm25a_ts_cache_tick() };
        if let Some(idx) = cache.touch_or_create(cfg, cur_gen, tick2) {
            let slot = &mut cache.slots[idx];
            let entry_bytes = 64 + in_bytes.len() + entry_val.as_ref().map_or(0, |b| b.len());
            if slot.bytes + entry_bytes > MEMO_MAX_BYTES {
                slot.map.clear();
                slot.bytes = 0;
            }
            slot.bytes += entry_bytes;
            slot.map.insert(in_bytes.into_boxed_slice(), entry_val);
        }
    }
    let _ = stem_uncached;
    Ok(ret_len)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ts_open(config: *const c_char, mcxt: *mut c_void) -> *mut c_void {
    pg_call(core::ptr::null_mut(), || {
        let name = unsafe { CStr::from_ptr(config) }.to_str().unwrap_or("");
        let oid = ts_config_oid(name)?;
        let mut raw = core::ptr::null_mut();
        host_try(|eb| unsafe {
            bm25a_palloc_try(
                mcxt,
                core::mem::size_of::<u32>(),
                false,
                false,
                &mut raw,
                eb,
            )
        })?;
        unsafe { *raw.cast::<u32>() = oid };
        Ok(raw)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_analyze_validate_stemmer(name: *const c_char) {
    pg_call(core::ptr::null_mut(), || {
        if unsafe { sift_analyze_stemmer(name) } != SIFT_STEM_TS {
            return Ok(());
        }
        let s = unsafe { CStr::from_ptr(name) }.to_str().unwrap_or("");
        let oid = ts_config_oid(s)?;
        let mut lenmap = 0;
        host_try(|eb| unsafe { bm25a_ts_config_lenmap_try(oid, &mut lenmap, eb) })?;
        if lenmap <= TS_NUMWORD {
            return Err(pg_ereport(
                ERR_INVALID_PARAM,
                &format!("text search configuration \"{s}\" maps no word tokens"),
                None,
                None,
            ));
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ts_begin(ts: *mut c_void) {
    if ts.is_null() {
        return;
    }
    ensure_memo_init();
    let cfg = unsafe { *ts.cast::<u32>() };
    let cur_gen = MEMO_GEN.load(Ordering::Relaxed);
    let tick = unsafe { bm25a_ts_cache_tick() };
    let mut cache = TS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let _ = cache.touch_or_create(cfg, cur_gen, tick);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ts_stem(ts: *mut c_void, w: *mut c_char, n: c_int) -> c_int {
    pg_call(core::ptr::null_mut(), || {
        let cfg = unsafe { *ts.cast::<u32>() };
        ts_stem_impl(cfg, w, n)
    })
}

/// Pure Rust synonym matcher for `SIFT_TESTING` `sift_test_syn_lexize`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_test_syn_lookup(
    map: *const c_char,
    input: *const c_char,
    len: c_int,
    out_ptr: *mut *const c_char,
    out_len: *mut c_int,
) -> bool {
    if map.is_null() || input.is_null() || len < 0 {
        return false;
    }
    let mbytes = unsafe { CStr::from_ptr(map).to_bytes() };
    let ibytes = unsafe { opt_slice(input.cast::<u8>(), len as usize) };
    let mut off = 0usize;
    while off < mbytes.len() {
        let rest = &mbytes[off..];
        let end = rest.iter().position(|&b| b == b',').unwrap_or(rest.len());
        let entry = &rest[..end];
        if let Some(eq) = entry.iter().position(|&b| b == b'=') {
            if eq == ibytes.len() && entry[..eq].eq_ignore_ascii_case(ibytes) {
                let val_off = off + eq + 1;
                let val_len = end - eq - 1;
                unsafe {
                    if !out_ptr.is_null() {
                        *out_ptr = map.add(val_off);
                    }
                    if !out_len.is_null() {
                        *out_len = val_len as c_int;
                    }
                }
                return true;
            }
        }
        off += if end < rest.len() { end + 1 } else { end };
    }
    false
}
