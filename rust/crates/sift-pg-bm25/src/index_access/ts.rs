use crate::SiftAnalyzerConfig;
use crate::analyze::builtin_stemmer;
use crate::guard::opt_slice;
use crate::index_access::host::system::{
    Bm25aLexRes, bm25a_ts_cache_room, bm25a_ts_cache_tick, bm25a_ts_register_hooks,
};
use crate::index_access::pg_call;
use crate::index_access::requests::{Lexize, Request};
use crate::index_access::safe_requests::{text_config, token_dictionaries, token_types};
use crate::index_access::sqlstate::INVALID_PARAMETER_VALUE;
use crate::lru_cache::lock_unpoison;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use sift_bm25::SIFT_MAX_TERM_BYTES;
use sift_host::SiftError;
use sift_pg_base::pg::PgError;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
#[derive(Copy, Clone)]
enum TokenKind {
    AsciiWord = 1,
    Word = 2,
    NumWord = 3,
}
const LEX_STOP: c_int = -1;

const MEMO_MAX_BYTES: usize = 8 * 1024 * 1024;
struct TsMemoSlot {
    cfg: u32,
    epoch_gen: u64,
    tick: u64,
    map: HashMap<Box<[u8]>, Option<Box<[u8]>>>,
    bytes: usize,
}
#[derive(Default)]
struct TsMemoCache {
    slots: Vec<TsMemoSlot>,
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
        self.slots.push(TsMemoSlot { cfg, epoch_gen, tick, map: HashMap::new(), bytes: 0 });
        Some(self.slots.len() - 1)
    }
}
static MEMO_REG: AtomicBool = AtomicBool::new(false);
static MEMO_GEN: AtomicU64 = AtomicU64::new(1);
static TS_CACHE: LazyLock<Mutex<TsMemoCache>> = LazyLock::new(|| Mutex::new(TsMemoCache::default()));
unsafe extern "C" fn ts_memo_invalidate(_arg: u64, _cacheid: c_int, _hashvalue: u32) {
    MEMO_GEN.fetch_add(1, Ordering::Relaxed);
}
unsafe extern "C" fn ts_slots_oldest(_ctx: *mut c_void) -> u64 {
    lock_unpoison(&TS_CACHE).oldest_tick()
}
unsafe extern "C" fn ts_slots_evict_one(_ctx: *mut c_void) -> bool {
    lock_unpoison(&TS_CACHE).evict_one()
}
unsafe extern "C" fn ts_slots_bytes(_ctx: *mut c_void) -> usize {
    lock_unpoison(&TS_CACHE).total_bytes()
}
fn ensure_memo_init() {
    if !MEMO_REG.swap(true, Ordering::AcqRel) {
        unsafe {
            static KIND: crate::caches_api::CacheRegistration = crate::caches_api::CacheRegistration::new(
                c"bm25_analyze_ts",
                crate::caches_api::CacheCallbacks {
                    oldest: ts_slots_oldest,
                    evict_one: ts_slots_evict_one,
                    evict_all: None,
                    bytes: Some(ts_slots_bytes),
                },
            );
            bm25a_ts_register_hooks(ts_memo_invalidate);
            KIND.register();
        }
    }
}
fn ts_config_oid(name: &str) -> Result<u32, SiftError> {
    ensure_memo_init();
    let cur_gen = MEMO_GEN.load(Ordering::Relaxed);
    {
        let c = lock_unpoison(&TS_CACHE);
        if c.cached_gen == cur_gen && c.cached_name == name {
            return Ok(c.cached_oid);
        }
    }
    let qualified =
        if !name.contains('.') && !name.starts_with('"') { format!("pg_catalog.{name}") } else { name.to_owned() };
    let q_c = std::ffi::CString::new(qualified)
        .map_err(|_| SiftError::invalid(format!("unknown sift stemmer \"{name}\"")))?;
    let Some(oid) = text_config(&q_c)? else {
        return Err(PgError::new(INVALID_PARAMETER_VALUE, format!("unknown sift stemmer \"{name}\"")).hint("Valid stemmers are \"en\", \"none\" and the names of text search configurations (with their schema unless they are in pg_catalog).").into());
    };
    let mut c = lock_unpoison(&TS_CACHE);
    c.cached_oid = oid;
    c.cached_gen = cur_gen;
    c.cached_name.clear();
    c.cached_name.push_str(name);
    Ok(oid)
}
fn classify_word(word: &[u8]) -> Option<TokenKind> {
    let (mut digit, mut alpha, mut ascii) = (false, false, true);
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
        TokenKind::NumWord
    } else if ascii {
        TokenKind::AsciiWord
    } else {
        TokenKind::Word
    })
}
fn lexize_pg(cfg: u32, kind: TokenKind, input: &[u8]) -> Result<Option<Vec<u8>>, SiftError> {
    let token = kind as i64;
    let config = u64::from(cfg);
    let ndicts = i64::from(token_dictionaries(cfg, kind as c_int)?);
    let mut cur = input.to_vec();
    let mut buf = [0u8; SIFT_MAX_TERM_BYTES * 2 + 64];
    for dictionary in 0..ndicts {
        let mut res = Bm25aLexRes::default();
        let request = Lexize {
            token,
            dictionary,
            length: cur.len() as i64,
            count: buf.len() as i64,
            config,
            word: cur.as_mut_ptr().cast(),
            lexemes: buf.as_mut_ptr().cast(),
            result: core::ptr::from_mut(&mut res).cast(),
        };
        unsafe { request.invoke() }?;
        let bytes = &buf[..(res.len.max(0) as usize).min(buf.len())];
        match res.status {
            0 => continue,
            1 => return Ok(None),
            2 => {
                cur.clear();
                cur.extend_from_slice(bytes);
            }
            3 => {
                return Ok(Some(if bytes.len() > SIFT_MAX_TERM_BYTES { input } else { bytes }.to_vec()));
            }
            _ => break,
        }
    }
    Ok(Some(Vec::new()))
}
fn ts_stem_impl(cfg: u32, input: &[u8]) -> Result<Option<Vec<u8>>, SiftError> {
    ensure_memo_init();
    let cur_gen = MEMO_GEN.load(Ordering::Relaxed);
    let tick = bm25a_ts_cache_tick();
    {
        let mut cache = lock_unpoison(&TS_CACHE);
        if let Some(idx) = cache.touch_or_create(cfg, cur_gen, tick)
            && let Some(hit) = cache.slots[idx].map.get(input)
        {
            return Ok(hit.as_deref().map(<[u8]>::to_vec));
        }
    }
    let Some(kind) = classify_word(input) else {
        return Ok(Some(input.to_vec()));
    };
    let result = lexize_pg(cfg, kind, input)?;
    let mut cache = lock_unpoison(&TS_CACHE);
    if let Some(idx) = cache.touch_or_create(cfg, cur_gen, bm25a_ts_cache_tick()) {
        let slot = &mut cache.slots[idx];
        let entry_bytes = 64 + input.len() + result.as_ref().map_or(0, Vec::len);
        if slot.bytes + entry_bytes > MEMO_MAX_BYTES {
            slot.map.clear();
            slot.bytes = 0;
        }
        slot.bytes += entry_bytes;
        slot.map.insert(input.into(), result.as_deref().map(Into::into));
    }
    Ok(result)
}
/// The dictionaries of a text search configuration.
#[derive(Copy, Clone, Debug)]
pub struct Lexemes {
    config: u32,
}

impl Lexemes {
    pub(crate) fn of(config: &SiftAnalyzerConfig) -> Result<Option<Self>, SiftError> {
        let Some(name) = config.text_search_config() else {
            return Ok(None);
        };
        let name = core::str::from_utf8(name).unwrap_or_default();
        Ok(Some(Self { config: ts_config_oid(name)? }))
    }

    /// Makes room for the words of one text in the cache.
    pub(crate) fn begin(self) {
        ensure_memo_init();
        let (generation, tick) = (MEMO_GEN.load(Ordering::Relaxed), bm25a_ts_cache_tick());
        lock_unpoison(&TS_CACHE).touch_or_create(self.config, generation, tick);
    }

    /// Replaces the first `length` bytes of `word` by its lexeme. Returns the new length, -1 for a stop word.
    pub(crate) fn stem(self, word: &mut [u8], length: usize) -> Result<i32, SiftError> {
        let Some(lexeme) = ts_stem_impl(self.config, &word[..length])? else {
            return Ok(LEX_STOP);
        };
        word[..lexeme.len()].copy_from_slice(&lexeme);
        Ok(lexeme.len() as i32)
    }
}
pub unsafe extern "C" fn sift_analyze_validate_stemmer(name: *const c_char) {
    unsafe {
        pg_call(None, || {
            let s = sift_pg_base::guard::cstr_or_empty(name);
            if builtin_stemmer(s.as_bytes()).is_some() {
                return Ok(());
            }
            let oid = ts_config_oid(s)?;
            let lenmap = token_types(oid)?;
            if lenmap <= TokenKind::NumWord as c_int {
                return Err(PgError::new(
                    INVALID_PARAMETER_VALUE,
                    format!("text search configuration \"{s}\" maps no word tokens"),
                )
                .into());
            }
            Ok(())
        });
    }
}
pub unsafe extern "C" fn sift_rs_bm25a_test_syn_lookup(
    map: *const c_char,
    input: *const c_char,
    len: c_int,
    out_ptr: *mut *const c_char,
    out_len: *mut c_int,
) -> bool {
    unsafe {
        if map.is_null() || input.is_null() || len < 0 {
            return false;
        }
        let mbytes = CStr::from_ptr(map).to_bytes();
        let ibytes = opt_slice(input.cast::<u8>(), len.max(0) as usize);
        for entry in mbytes.split(|&b| b == b',') {
            if let Some(eq) = entry.iter().position(|&b| b == b'=')
                && eq == ibytes.len()
                && entry[..eq].eq_ignore_ascii_case(ibytes)
            {
                let val = &entry[eq + 1..];
                if !out_ptr.is_null() {
                    *out_ptr = val.as_ptr().cast();
                }
                sift_pg_base::guard::write_opt(out_len, val.len() as i32);
                return true;
            }
        }
        false
    }
}
