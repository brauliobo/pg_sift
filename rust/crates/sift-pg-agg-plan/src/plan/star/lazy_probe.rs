use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::abi::star::{
    CSiftStarProbe, CSiftStarRow, SIFT_STAR_MAX_KEYS, SIFT_STAR_MAX_PAY, SSC_STR, star_hash_bytes64, star_mix64,
};
use crate::plan::bridge::support::bit_at;
use crate::plan::star::exec::{sift_rs_star_dim_free_buffers, sift_star_dim_init};
use crate::plan::star::probe::sift_star_dict_hash;
use core::cmp::Ordering;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::agg::{SVEC_DICT32, SVEC_I32, SVEC_I64};
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_agg_abi::vector::{CSiftStrView, CSiftVec};
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
use sift_pg_core::sys::root::host_alloc_in;
use sift_planner::runtime_layout::{lazy_grow_exceeds_budget, lazy_range_can_extend, lazy_should_reset_budget};
use sift_vec::VEC_LEN;
pub const LAZY_MEMO_INIT: u32 = 64;
pub use sift_abi::ffi::CItemPointerData;
/// C-ABI mirror of `LazyMemoKey` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CLazyMemoKey {
    pub ival: [i64; SIFT_STAR_MAX_KEYS],
    pub soff: [u32; SIFT_STAR_MAX_KEYS],
    pub slen: [u32; SIFT_STAR_MAX_KEYS],
}
/// C-ABI mirror of `LazyMemoEntry` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CLazyMemoEntry {
    pub hash: u64,
    pub row: u32,
    pub used: bool,
    pub _pad: [u8; 3],
    pub key: CLazyMemoKey,
}
const _: () = assert!(size_of::<CLazyMemoEntry>() == 144);
/// C-ABI mirror of `LazySharedEnt` (`src/agg/star/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLazySharedEnt {
    pub hash: u64,
    pub used: bool,
    pub found: bool,
    pub tid: CItemPointerData,
    pub pay_valid: u32,
    pub _pad0: u32,
    pub key: CLazyMemoKey,
    pub pay_null: [bool; SIFT_STAR_MAX_PAY],
    pub pay_i: [i64; SIFT_STAR_MAX_PAY],
    pub pay_off: [u32; SIFT_STAR_MAX_PAY],
    pub pay_len: [u32; SIFT_STAR_MAX_PAY],
}
const _: () = assert!(size_of::<CLazySharedEnt>() == 424);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLazyProbeView {
    pub(super) lz_raw: *mut c_void,
    pub(super) cx: *mut HostMemCtx,
    pub(super) dim_cx: *mut HostMemCtx,
    pub nkeys: c_int,
    pub npay: c_int,
    pub can_range: bool,
    pub key_cls: [u8; SIFT_STAR_MAX_KEYS],
    pub pay_cls: [u8; SIFT_STAR_MAX_PAY],
    pub col_to_key: [u8; SIFT_STAR_MAX_KEYS],
    pub(super) memo: *mut *mut CLazyMemoEntry,
    pub(super) memo_cap: *mut u32,
    pub(super) memo_used: *mut u32,
    pub(super) memo_arena: *mut *mut c_char,
    pub(super) memo_arena_used: *mut u64,
    pub(super) memo_arena_cap: *mut u64,
    pub orig_budget: u64,
    pub shared_pay_map: [i8; SIFT_STAR_MAX_PAY],
    pub shared_pay_mask: u32,
    pub sh_present: bool,
    pub _pad1: [u8; 3],
    pub(super) sh_cx: *mut HostMemCtx,
    pub(super) sh_ht: *mut *mut CLazySharedEnt,
    pub(super) sh_cap: *mut u32,
    pub(super) sh_used: *mut u32,
    pub(super) sh_arena: *mut *mut c_char,
    pub(super) sh_arena_used: *mut u64,
    pub(super) sh_arena_cap: *mut u64,
    pub sh_budget: u64,
}
sift_pg_base::from_zeros!(CLazyProbeView);
/// The key of one fact row or memo slot: a number or a string per key column, by its class.
#[derive(Clone, Copy, Debug)]
pub struct LazyKeys {
    pub ints: [i64; SIFT_STAR_MAX_KEYS],
    pub strs: [CSiftStrView; SIFT_STAR_MAX_KEYS],
}
impl Default for LazyKeys {
    fn default() -> Self {
        Self { ints: [0; SIFT_STAR_MAX_KEYS], strs: [CSiftStrView::empty(); SIFT_STAR_MAX_KEYS] }
    }
}
/// The rows of one chunk that wait for a lookup, and the memo slots that the chunk added.
#[derive(Debug)]
pub struct LazyChunk {
    pub pending_row: [u32; VEC_LEN],
    pub pending_slot: [u32; VEC_LEN],
    pub npending: usize,
    pub unique_slots: [u32; VEC_LEN],
    pub nunique: usize,
}
impl Default for LazyChunk {
    fn default() -> Self {
        let empty = [0; VEC_LEN];
        Self { pending_row: empty, pending_slot: empty, npending: 0, unique_slots: empty, nunique: 0 }
    }
}
/// What the table of all processes holds for a key.
#[derive(Debug)]
pub enum LazyShared {
    Miss,
    NoRow,
    Row,
    /// A row of which this scan needs a column that the entry does not have yet.
    Partial(*mut CLazySharedEnt),
}
#[derive(Clone, Copy)]
enum Arena {
    Memo,
    Shared,
}
impl Arena {
    fn put(self, view: &CLazyProbeView, bytes: &[u8]) -> u32 {
        let (cx, arena, used, cap) = match self {
            Self::Memo => (view.cx, view.memo_arena, view.memo_arena_used, view.memo_arena_cap),
            Self::Shared => (view.sh_cx, view.sh_arena, view.sh_arena_used, view.sh_arena_cap),
        };
        let len = bytes.len();
        if len == 0 {
            return 0;
        }
        unsafe {
            let (cur_used, cur_cap) = (*used, *cap);
            if cur_used + len as u64 > cur_cap {
                let ncap = (cur_cap * 2).max(cur_used + len as u64);
                let np = if (*arena).is_null() {
                    host_alloc_in(cx, ncap as usize, 8, false)
                } else {
                    crate::c::sift_host_realloc(
                        (*arena).cast(),
                        ptr::null_mut(),
                        (ncap as usize).max(1),
                        ptr::null_mut(),
                    )
                };
                *arena = np.cast();
                *cap = ncap;
            }
            let off = cur_used as usize;
            opt_slice_mut((*arena).cast::<u8>(), *cap as usize)[off..off + len].copy_from_slice(bytes);
            *used = cur_used + len as u64;
            off as u32
        }
    }
}
struct OpenTable<'a, E> {
    cx: *mut HostMemCtx,
    entries: &'a mut *mut E,
    capacity: &'a mut u32,
}
fn grow_open_table<E: Copy>(
    OpenTable { cx, entries: table_ptr, capacity: cap_ptr }: OpenTable<'_, E>,
    is_used: fn(&E) -> bool,
    hash_of: fn(&E) -> u64,
) {
    unsafe {
        let old_cap = *cap_ptr;
        let (ncap, src) = (old_cap * 2, *table_ptr);
        let dst = host_alloc_in(cx, ncap as usize * size_of::<E>(), 8, true).cast::<E>();
        let dst_s = opt_slice_mut(dst, ncap as usize);
        let mask = ncap - 1;
        for &e in opt_slice(src, old_cap as usize) {
            if is_used(&e) {
                let mut at = (hash_of(&e) as u32) & mask;
                for _ in 0..ncap {
                    if !is_used(&dst_s[at as usize]) {
                        break;
                    }
                    at = (at + 1) & mask;
                }
                dst_s[at as usize] = e;
            }
        }
        crate::c::sift_host_free(src);
        *table_ptr = dst;
        *cap_ptr = ncap;
    }
}
fn memo_reset(v: &CLazyProbeView, d: &mut CSiftStarDim) {
    unsafe {
        let mut sh = d.shape;
        sh.budget = v.orig_budget;
        d.lazy = ptr::null_mut();
        sift_rs_star_dim_free_buffers(d);
        sift_star_dim_init(d, &sh);
        d.dense = false;
        d.unique_keys = true;
        d.finished = true;
        d.lazy = v.lz_raw;
        if *v.memo_cap > LAZY_MEMO_INIT {
            let nm = host_alloc_in(v.cx, LAZY_MEMO_INIT as usize * size_of::<CLazyMemoEntry>(), 8, true)
                .cast::<CLazyMemoEntry>();
            crate::c::sift_host_free(*v.memo);
            *v.memo_cap = LAZY_MEMO_INIT;
            *v.memo = nm;
        } else {
            sift_pg_base::guard::opt_slice_mut(
                (*v.memo).cast::<u8>(),
                ((*v.memo_cap).max(0) as usize) * size_of::<CLazyMemoEntry>(),
            )
            .fill(0);
        }
        if *v.memo_arena_cap > 1024 {
            let na = host_alloc_in(v.cx, 1024, 8, false).cast::<c_char>();
            crate::c::sift_host_free(*v.memo_arena);
            *v.memo_arena_cap = 1024;
            *v.memo_arena = na;
        }
        *v.memo_used = 0;
        *v.memo_arena_used = 0;
    }
}
fn probe_open_slot<E>(
    ht: &[E],
    hash: u64,
    nkeys: usize,
    kcls: &[u8; SIFT_STAR_MAX_KEYS],
    arena: &[u8],
    keys: &LazyKeys,
    is_used: fn(&E) -> bool,
    hash_of: fn(&E) -> u64,
    key_of: fn(&E) -> &CLazyMemoKey,
) -> u32 {
    let mask = ht.len() as u32 - 1;
    let mut at = (hash as u32) & mask;
    while is_used(&ht[at as usize])
        && (hash_of(&ht[at as usize]) != hash || !lazy_key_eq(nkeys, kcls, arena, key_of(&ht[at as usize]), keys))
    {
        at = (at + 1) & mask;
    }
    at
}
#[inline]
fn lazy_key_eq(
    nkeys: usize,
    kcls: &[u8; SIFT_STAR_MAX_KEYS],
    arena: &[u8],
    mk: &CLazyMemoKey,
    keys: &LazyKeys,
) -> bool {
    for k in 0..nkeys {
        if u32::from(kcls[k]) == SSC_STR {
            if mk.slen[k] != keys.strs[k].len {
                return false;
            }
            let len = mk.slen[k] as usize;
            if len > 0 {
                let a = &arena[mk.soff[k] as usize..][..len];
                if a != keys.strs[k].as_bytes() {
                    return false;
                }
            }
        } else if mk.ival[k] != keys.ints[k] {
            return false;
        }
    }
    true
}
#[inline]
fn fill_memo_key(v: &CLazyProbeView, arena: Arena, mk: &mut CLazyMemoKey, keys: &LazyKeys) {
    for k in 0..v.nkeys as usize {
        if u32::from(v.key_cls[k]) == SSC_STR {
            mk.soff[k] = arena.put(v, keys.strs[k].as_bytes());
            mk.slen[k] = keys.strs[k].len;
        } else {
            mk.ival[k] = keys.ints[k];
        }
    }
}
#[inline]
fn vec_int_at(vec: &CSiftVec, r: usize) -> i64 {
    unsafe {
        match vec.ty() {
            SVEC_I32 => i64::from(opt_slice(vec.data_mut_ptr().cast::<i32>(), r + 1)[r]),
            SVEC_I64 => opt_slice(vec.data_mut_ptr().cast::<i64>(), r + 1)[r],
            _ => 0,
        }
    }
}
#[inline]
fn vec_str_at(vec: &CSiftVec, r: usize) -> CSiftStrView {
    unsafe {
        if vec.ty() == SVEC_DICT32 {
            let gd = &*vec.dict_ptr().cast::<CSiftGranuleDict>();
            let code = opt_slice(vec.data_mut_ptr().cast::<u32>(), r + 1)[r] as usize;
            let offs = opt_slice(gd.off, code + 2);
            let (start, end) = (offs[code] as usize, offs[code + 1] as usize);
            crate::hooks::make_strview(&opt_slice(gd.bytes.cast::<u8>(), end)[start..end])
        } else {
            opt_slice(vec.data_mut_ptr().cast::<CSiftStrView>(), r + 1)[r]
        }
    }
}
fn cmp_miss_slots(
    memo: &[CLazyMemoEntry],
    arena: &[u8],
    nkeys: usize,
    col_to_key: &[u8],
    key_cls: &[u8],
    a: u32,
    b: u32,
) -> Ordering {
    let (ka, kb) = (&memo[a as usize].key, &memo[b as usize].key);
    let arena_slice = |off: u32, len: u32| -> &[u8] {
        let (o, n) = (off as usize, len as usize);
        if n == 0 { &[] } else { arena.get(o..o + n).unwrap_or(&[]) }
    };
    for &kc in &col_to_key[..nkeys] {
        let k = kc as usize;
        let ord = if u32::from(key_cls[k]) == SSC_STR {
            arena_slice(ka.soff[k], ka.slen[k]).cmp(arena_slice(kb.soff[k], kb.slen[k]))
        } else {
            ka.ival[k].cmp(&kb.ival[k])
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    Ordering::Equal
}
pub fn sift_rs_lazy_maybe_reset(view: &CLazyProbeView, d: &mut CSiftStarDim) {
    unsafe {
        let reset = lazy_should_reset_budget(
            d.bytes,
            *view.memo_cap,
            size_of::<CLazyMemoEntry>() as u64,
            *view.memo_arena_cap,
            view.orig_budget,
            u64::from(LAZY_MEMO_INIT),
        );
        if reset {
            memo_reset(view, d);
        }
    }
}
/// Probes the memo with the rows from `base` on, one for each element of `match_out`.
pub fn sift_rs_lazy_probe_chunk(
    view: &CLazyProbeView,
    d: &mut CSiftStarDim,
    probe: &CSiftStarProbe,
    base: u32,
    match_out: &mut [MaybeUninit<u32>],
    out: &mut LazyChunk,
) -> u32 {
    unsafe {
        let (nkeys, chunk) = (view.nkeys as usize, match_out.len() as u32);
        let (mut hits, mut npending, mut nunique) = (0u32, 0usize, 0usize);
        if u64::from(*view.memo_used + chunk) * 10 >= u64::from(*view.memo_cap) * 7 {
            if lazy_grow_exceeds_budget(
                d.bytes,
                *view.memo_cap,
                size_of::<CLazyMemoEntry>() as u64,
                *view.memo_arena_cap,
                view.orig_budget,
            ) {
                memo_reset(view, d);
            }
            while u64::from(*view.memo_used + chunk) * 10 >= u64::from(*view.memo_cap) * 7 {
                grow_open_table(
                    OpenTable { cx: view.cx, entries: &mut *view.memo, capacity: &mut *view.memo_cap },
                    |e| e.used,
                    |e| e.hash,
                );
            }
        }
        for (r, matched) in (base..).zip(match_out) {
            let matched = matched.write(0);
            if !bit_at(
                (!probe.active.is_null()).then(|| crate::guard::opt_slice(probe.active, ((r) as usize >> 6) + 1)),
                r,
            ) {
                continue;
            }
            let mut keys = LazyKeys::default();
            let (mut hash, mut any_null) = (0u64, false);
            for k in 0..nkeys {
                let kv = &*probe.key[k];
                if !kv.valid_at(r as usize) {
                    any_null = true;
                    break;
                }
                if u32::from(view.key_cls[k]) == SSC_STR {
                    let sv = vec_str_at(kv, r as usize);
                    keys.strs[k] = sv;
                    let kh = if kv.ty() == SVEC_DICT32 {
                        let code = opt_slice(kv.data_mut_ptr().cast::<u32>(), r as usize + 1)[r as usize];
                        sift_star_dict_hash(&*kv.dict_ptr().cast(), code)
                    } else {
                        let b = sv.as_bytes();
                        star_hash_bytes64(b)
                    };
                    hash = star_mix64(hash.wrapping_mul(31).wrapping_add(kh));
                } else {
                    let iv = vec_int_at(kv, r as usize);
                    keys.ints[k] = iv;
                    hash = star_mix64(hash.wrapping_mul(31).wrapping_add(star_mix64(iv as u64)));
                }
            }
            if any_null {
                continue;
            }
            {
                let memo_s = opt_slice_mut(*view.memo, *view.memo_cap as usize);
                let at = probe_open_slot(
                    memo_s,
                    hash,
                    nkeys,
                    &view.key_cls,
                    opt_slice((*view.memo_arena).cast(), *view.memo_arena_used as usize),
                    &keys,
                    |e| e.used,
                    |e| e.hash,
                    |e| &e.key,
                );
                let ent = &mut memo_s[at as usize];
                if ent.used {
                    if ent.row == u32::MAX {
                        out.pending_row[npending] = r;
                        out.pending_slot[npending] = at;
                        npending += 1;
                    } else {
                        *matched = ent.row;
                        if ent.row != 0 {
                            hits += 1;
                        }
                    }
                    continue;
                }
                ent.used = true;
                ent.hash = hash;
                ent.row = u32::MAX;
                fill_memo_key(view, Arena::Memo, &mut ent.key, &keys);
                *view.memo_used += 1;
                out.unique_slots[nunique] = at;
                nunique += 1;
                out.pending_row[npending] = r;
                out.pending_slot[npending] = at;
                npending += 1;
            }
        }
        if nunique > 1 {
            let memo = sift_pg_base::guard::opt_slice(*view.memo, *view.memo_cap as usize);
            let arena = sift_pg_base::guard::opt_slice((*view.memo_arena).cast::<u8>(), *view.memo_arena_used as usize);
            let nkeys = view.nkeys as usize;
            sift_host::sort::sort_unstable_by(&mut out.unique_slots[..nunique], &mut |&a, &b| {
                cmp_miss_slots(memo, arena, nkeys, &view.col_to_key, &view.key_cls, a, b)
            });
        }
        (out.npending, out.nunique) = (npending, nunique);
        hits
    }
}
/// The hash and the key of memo slot `slot`; the strings stay in the memo arena.
pub fn sift_rs_lazy_extract_slot_keys(view: &CLazyProbeView, slot: u32) -> (u64, LazyKeys) {
    unsafe {
        let memo = crate::guard::opt_slice(*view.memo, *view.memo_cap as usize);
        let ent = &memo[slot as usize];
        let arena = crate::guard::opt_slice((*view.memo_arena).cast::<u8>(), *view.memo_arena_used as usize);
        let mut keys = LazyKeys::default();
        for k in 0..view.nkeys as usize {
            if u32::from(view.key_cls[k]) == SSC_STR {
                let len = ent.key.slen[k] as usize;
                let bytes = if len > 0 {
                    arena.get(ent.key.soff[k] as usize..ent.key.soff[k] as usize + len).unwrap_or(&[])
                } else {
                    &[]
                };
                keys.strs[k] = crate::hooks::make_strview(bytes);
            } else {
                keys.ints[k] = ent.key.ival[k];
            }
        }
        (ent.hash, keys)
    }
}
pub fn sift_rs_lazy_shared_probe(
    view: &CLazyProbeView,
    hash: u64,
    keys: &LazyKeys,
    row: &mut CSiftStarRow,
) -> LazyShared {
    unsafe {
        if !view.sh_present {
            return LazyShared::Miss;
        }
        let at = shared_slot(view, hash, keys);
        let ent = &mut opt_slice_mut(*view.sh_ht, *view.sh_cap as usize)[at as usize];
        if !ent.used {
            return LazyShared::Miss;
        }
        if !ent.found {
            return LazyShared::NoRow;
        }
        if (ent.pay_valid & view.shared_pay_mask) != view.shared_pay_mask {
            return LazyShared::Partial(ptr::from_mut(ent));
        }
        *row = sift_pg_base::zero::FromZeros::new_zeroed();
        sift_rs_lazy_shared_finish_row(view, ent, keys, 0, row);
        LazyShared::Row
    }
}
pub fn sift_rs_lazy_shared_finish_row(
    view: &CLazyProbeView,
    e: &CLazySharedEnt,
    keys: &LazyKeys,
    filled_mask: u32,
    row: &mut CSiftStarRow,
) {
    unsafe {
        let arena = if view.sh_arena.is_null() {
            &[][..]
        } else {
            opt_slice((*view.sh_arena).cast::<u8>(), *view.sh_arena_used as usize)
        };
        for k in 0..view.nkeys as usize {
            row.key_null[k] = false;
            if u32::from(view.key_cls[k]) == SSC_STR {
                row.key_p[k] = keys.strs[k].as_bytes().as_ptr().cast();
                row.key_len[k] = keys.strs[k].len;
            } else {
                row.key_i[k] = keys.ints[k];
            }
        }
        for p in 0..view.npay as usize {
            if ((filled_mask >> p) & 1) != 0 {
                continue;
            }
            let sp = view.shared_pay_map[p] as usize;
            row.pay_null[p] = e.pay_null[sp];
            if e.pay_null[sp] {
                continue;
            }
            if u32::from(view.pay_cls[p]) == SSC_STR {
                row.pay_p[p] =
                    if e.pay_len[sp] > 0 { arena[e.pay_off[sp] as usize..].as_ptr().cast() } else { c"".as_ptr() };
                row.pay_len[p] = e.pay_len[sp];
            } else {
                row.pay_i[p] = e.pay_i[sp];
            }
        }
    }
}
pub fn sift_rs_lazy_shared_put_pay(view: &CLazyProbeView, e: &mut CLazySharedEnt, p: c_int, row: &CSiftStarRow) {
    unsafe {
        let (r, pi) = (row, p as usize);
        let sp = view.shared_pay_map[pi] as usize;
        e.pay_null[sp] = r.pay_null[pi];
        if !r.pay_null[pi] {
            if u32::from(view.pay_cls[pi]) == SSC_STR {
                e.pay_off[sp] =
                    Arena::Shared.put(view, crate::guard::opt_slice(r.pay_p[pi].cast::<u8>(), r.pay_len[pi] as usize));
                e.pay_len[sp] = r.pay_len[pi];
            } else {
                e.pay_i[sp] = r.pay_i[pi];
            }
        }
        e.pay_valid |= 1u32 << sp;
    }
}
/// Keeps the outcome of a lookup for the other processes; `found` is the row and its place in the table.
pub fn sift_rs_lazy_shared_store(
    view: &CLazyProbeView,
    hash: u64,
    keys: &LazyKeys,
    found: Option<(&CSiftStarRow, CItemPointerData)>,
) {
    unsafe {
        if !view.sh_present {
            return;
        }
        let cap_bytes = *view.sh_arena_cap + u64::from(*view.sh_cap) * size_of::<CLazySharedEnt>() as u64;
        if cap_bytes >= view.sh_budget {
            return;
        }
        if *view.sh_used * 10 >= *view.sh_cap * 7 {
            if *view.sh_arena_cap + u64::from(*view.sh_cap) * 2 * size_of::<CLazySharedEnt>() as u64 > view.sh_budget {
                return;
            }
            grow_open_table(
                OpenTable { cx: view.sh_cx, entries: &mut *view.sh_ht, capacity: &mut *view.sh_cap },
                |e| e.used,
                |e| e.hash,
            );
        }
        let at = shared_slot(view, hash, keys);
        let ent = &mut opt_slice_mut(*view.sh_ht, *view.sh_cap as usize)[at as usize];
        if !ent.used {
            ent.used = true;
            ent.hash = hash;
            ent.found = found.is_some();
            ent.pay_valid = 0;
            ent.tid = CItemPointerData::INVALID;
            fill_memo_key(view, Arena::Shared, &mut ent.key, keys);
            *view.sh_used += 1;
        }
        if let Some((row, tid)) = found {
            if tid.is_valid() {
                ent.tid = tid;
            }
            for p in 0..view.npay as usize {
                let sp = view.shared_pay_map[p] as usize;
                if ((ent.pay_valid >> sp) & 1) == 0 {
                    sift_rs_lazy_shared_put_pay(view, ent, p as i32, row);
                }
            }
        }
    }
}
pub fn sift_rs_lazy_range_end(view: &CLazyProbeView, uncached: &[u32], u: u32) -> u32 {
    let nuncached = uncached.len() as u32;
    if !view.can_range || u + 1 >= nuncached {
        return u + 1;
    }
    let nkeys = view.nkeys as usize;
    let last_k = view.col_to_key[nkeys - 1] as usize;
    unsafe {
        let memo = opt_slice(*view.memo, *view.memo_cap as usize);
        let arena = opt_slice((*view.memo_arena).cast::<u8>(), *view.memo_arena_used as usize);
        let k0 = &memo[uncached[u as usize] as usize].key;
        let start_v = k0.ival[last_k];
        let (mut prev_v, mut end) = (start_v, u);
        while end + 1 < nuncached {
            let kn = &memo[uncached[(end + 1) as usize] as usize].key;
            let mut prefix_eq = true;
            for c in 0..nkeys - 1 {
                let k = view.col_to_key[c] as usize;
                if u32::from(view.key_cls[k]) == SSC_STR {
                    if k0.slen[k] != kn.slen[k] {
                        prefix_eq = false;
                        break;
                    }
                    let len = k0.slen[k] as usize;
                    if len > 0 && arena[k0.soff[k] as usize..][..len] != arena[kn.soff[k] as usize..][..len] {
                        prefix_eq = false;
                        break;
                    }
                } else if k0.ival[k] != kn.ival[k] {
                    prefix_eq = false;
                    break;
                }
            }
            let nv = kn.ival[last_k];
            if !prefix_eq || !lazy_range_can_extend(start_v, prev_v, nv) {
                break;
            }
            prev_v = nv;
            end += 1;
        }
        end + 1
    }
}
pub fn sift_rs_lazy_probe_scatter(view: &CLazyProbeView, chunk: &LazyChunk, match_out: &mut [MaybeUninit<u32>]) -> u32 {
    let mut hits = 0u32;
    let n = chunk.npending;
    let memo = unsafe { crate::guard::opt_slice(*view.memo, *view.memo_cap as usize) };
    for (&row, &slot) in chunk.pending_row[..n].iter().zip(&chunk.pending_slot[..n]) {
        let row_id = memo[slot as usize].row;
        match_out[row as usize].write(row_id);
        if row_id != 0 {
            hits += 1;
        }
    }
    hits
}
fn shared_slot(view: &CLazyProbeView, hash: u64, keys: &LazyKeys) -> u32 {
    unsafe {
        probe_open_slot(
            crate::guard::opt_slice(*view.sh_ht, *view.sh_cap as usize),
            hash,
            view.nkeys as usize,
            &view.key_cls,
            crate::guard::opt_slice((*view.sh_arena).cast(), *view.sh_arena_used as usize),
            keys,
            |e| e.used,
            |e| e.hash,
            |e| &e.key,
        )
    }
}
