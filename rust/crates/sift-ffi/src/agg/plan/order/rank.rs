//! Live Rust engine for `Sift Sort` (hybrid direct scalar + value-rank LSD radix sort
//! + tie-group tail sort), replacing `src/agg/order/rank.c` (851 LOC).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_planner::r3_order::{
    PackedRow, PackedRow128, RANK_MAX_KEYS, RANK_SAMPLE, RankKeyKind, maxalign, rank_bit_width_u32,
    rank_bit_width_u64, rank_hash_bytes, rank_hash_u64, rank_lsd_radix_sort_64,
    rank_lsd_radix_sort_128, rank_mask_byval, rank_pack64_push, rank_pack128_push,
};

use crate::c_host::sift_host_check_interrupts;

use super::bsort::{
    CSiftBlockSort, sift_rs_bsort_begin_tuple, sift_rs_bsort_finish, sift_rs_bsort_put_slot,
};
use super::rank_tail::{
    fallible_sort, rank_cmp_direct, rank_demote_varied, rank_direct_isnull, rank_direct_put,
    rank_free_hash, rank_prefix_sort, rank_tie_sort, rank_varlena_eq, varlena_is_extended,
    varlena_parts,
};
use crate::r3_f1_ws_ffi::scan::check_status;

#[allow(unused_imports)]
use crate::abi::consts::MAX_ALLOC_SIZE;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRankKeyInit {
    pub att: i16,
    pub sortop: u32,
    pub collation: u32,
    pub nulls_first: bool,
    pub reverse: bool,
    pub typlen: i16,
    pub byval: bool,
    pub init_kind: u32,
    pub ssup: *mut c_void,
}

#[derive(Debug)]
pub struct RankKeyState {
    pub att: i16,
    pub sortop: u32,
    pub collation: u32,
    pub nulls_first: bool,
    pub reverse: bool,
    pub typlen: i16,
    pub byval: bool,
    pub ssup: *mut c_void,
    pub init_kind: RankKeyKind,
    pub kind: RankKeyKind,
    pub valcxt: *mut c_void,
    pub slot: Vec<u32>,
    pub mask: u32,
    pub val: Vec<usize>,
    pub hash: Vec<u32>,
    pub nd: u32,
    pub cap: u32,
    pub ids: Vec<u32>,
    pub u32_vals: Vec<u32>,
    pub u64_vals: Vec<u64>,
    pub nullbits: Vec<u64>,
    pub min_u: u64,
    pub max_u: u64,
    pub has_null: bool,
    pub has_val: bool,
    pub row_bytes: usize,
    pub hash_bytes: usize,
}

#[derive(Debug)]
pub struct RankState {
    pub keys: Vec<RankKeyState>,
    pub pcxt: *mut c_void,
    pub cxt: *mut c_void,
    pub tupcxt: *mut c_void,
    pub rowcxt: *mut c_void,
    pub desc: *mut c_void,
    pub child: *mut c_void,
    pub scan_slot: *mut c_void,
    pub tups: Vec<*mut u8>,
    pub nrows: u64,
    pub cap: usize,
    pub bytes: usize,
    pub key_bytes: usize,
    pub perm: Vec<u32>,
    pub prefix_keys: i32,
    pub ntie_groups: u64,
    pub done: bool,
    pub ts: *mut CSiftBlockSort,
    pub why_code: u8, // 0 = none, 1 = "memory", 2 = "distinct values"
    pub random: bool,
    pub current: u64,
    pub eof: bool,
    pub mark: u64,
    pub mark_eof: bool,
    pub mem: usize,
}

pub(crate) use crate::agg::plan::order::host::{
    sift_apc_rank_apply_cmp, sift_apc_rank_clear_slot, sift_apc_rank_cxt_alloc,
    sift_apc_rank_cxt_delete, sift_apc_rank_cxt_mem, sift_apc_rank_cxt_new,
    sift_apc_rank_cxt_reset, sift_apc_rank_detoast, sift_apc_rank_exec_child, sift_apc_rank_pfree,
    sift_apc_rank_rstat_skip, sift_apc_rank_slot_drop, sift_apc_rank_slot_getattr,
    sift_apc_rank_slot_new, sift_apc_rank_store_tuple, sift_apc_rank_toast_raw_size,
    sift_apc_rank_work_mem_bytes,
};

pub(crate) fn kind_from_u32(v: u32) -> RankKeyKind {
    match v {
        1 => RankKeyKind::DirectI32,
        2 => RankKeyKind::DirectI64,
        3 => RankKeyKind::DirectU64,
        4 => RankKeyKind::Raw,
        _ => RankKeyKind::Ranked,
    }
}

unsafe fn rank_key_reset(k: &mut RankKeyState) {
    if !k.valcxt.is_null() {
        // SAFETY: deletes key's value context.
        unsafe { sift_apc_rank_cxt_delete(k.valcxt) };
        k.valcxt = ptr::null_mut();
    }
    k.kind = k.init_kind;
    k.slot = Vec::new();
    k.val = Vec::new();
    k.hash = Vec::new();
    k.ids = Vec::new();
    k.u32_vals = Vec::new();
    k.u64_vals = Vec::new();
    k.nullbits = Vec::new();
    k.nd = 0;
    k.cap = 0;
    k.mask = 0;
    k.min_u = 0;
    k.max_u = 0;
    k.has_null = false;
    k.has_val = false;
    k.row_bytes = 0;
    k.hash_bytes = 0;
}

unsafe fn rank_same(k: &RankKeyState, a: usize, b: usize) -> bool {
    if k.byval {
        return a == b;
    }
    if k.typlen != -1 {
        // SAFETY: fixed-width pass-by-ref datums.
        return unsafe {
            slice::from_raw_parts(a as *const u8, k.typlen as usize)
                == slice::from_raw_parts(b as *const u8, k.typlen as usize)
        };
    }
    // SAFETY: non-external varlena pointers.
    unsafe { rank_varlena_eq(a, b) }
}

unsafe fn rank_hash(k: &RankKeyState, d: usize) -> u32 {
    if k.byval {
        return rank_hash_u64(d as u64);
    }
    if k.typlen == -1 {
        // SAFETY: non-external varlena pointer.
        let (ptr, len, _) = unsafe { varlena_parts(d as *const u8) };
        let bytes = if len == 0 {
            &[]
        } else {
            // SAFETY: payload slice of `len` bytes.
            unsafe { slice::from_raw_parts(ptr, len) }
        };
        return rank_hash_bytes(bytes);
    }
    // SAFETY: fixed-width pass-by-ref datum.
    let bytes = unsafe { slice::from_raw_parts(d as *const u8, k.typlen as usize) };
    rank_hash_bytes(bytes)
}

fn rank_key_grow(key_bytes: &mut usize, k: &mut RankKeyState) {
    let ncap = if k.cap != 0 { k.cap * 2 } else { 64 };
    let nmask = ncap * 2 - 1;
    let added = ((ncap - k.cap) as usize) * (size_of::<usize>() + 3 * size_of::<u32>());
    let mut nslot = vec![0u32; (nmask + 1) as usize];
    k.val.reserve((ncap as usize).saturating_sub(k.val.len()));
    k.hash.reserve((ncap as usize).saturating_sub(k.hash.len()));
    for i in 0..(k.nd as usize) {
        let mut at = k.hash[i] & nmask;
        while nslot[at as usize] != 0 {
            at = (at + 1) & nmask;
        }
        nslot[at as usize] = (i as u32) + 1;
    }
    k.slot = nslot;
    k.mask = nmask;
    k.hash_bytes += added;
    *key_bytes += added;
    k.cap = ncap;
}

unsafe fn rank_intern(
    cxt: *mut c_void,
    rowcxt: *mut c_void,
    key_bytes: &mut usize,
    k: &mut RankKeyState,
    mut d: usize,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    if k.byval {
        d = rank_mask_byval(k.typlen, d as u64) as usize;
    } else if k.typlen == -1 {
        // SAFETY: inspects varlena header.
        let is_ext = unsafe { varlena_is_extended(d as *const u8) };
        if is_ext {
            // SAFETY: detoasts packed varlena in `rowcxt`.
            check_status(unsafe { sift_apc_rank_detoast(rowcxt, d, &mut d, err) })?;
        }
    }
    // SAFETY: `d` is masked or detoasted.
    let h = unsafe { rank_hash(k, d) };
    if k.nd.saturating_mul(2) >= k.cap {
        rank_key_grow(key_bytes, k);
    }
    let mut at = h & k.mask;
    while k.slot[at as usize] != 0 {
        let i = (k.slot[at as usize] - 1) as usize;
        // SAFETY: compares interned value against `d`.
        if k.hash[i] == h && unsafe { rank_same(k, k.val[i], d) } {
            return Ok((i as u32) + 1);
        }
        at = (at + 1) & k.mask;
    }
    if !k.byval {
        let len = if k.typlen == -1 {
            // SAFETY: reads total packed varlena size.
            let (_, _, total) = unsafe { varlena_parts(d as *const u8) };
            total
        } else {
            k.typlen as usize
        };
        if k.valcxt.is_null() {
            // SAFETY: creates value context under `cxt`.
            check_status(unsafe {
                sift_apc_rank_cxt_new(cxt, c"sift rank key".as_ptr(), &mut k.valcxt, err)
            })?;
        }
        let mut copy: *mut u8 = ptr::null_mut();
        // SAFETY: allocates `len` bytes in `k.valcxt`.
        check_status(unsafe { sift_apc_rank_cxt_alloc(k.valcxt, len, &mut copy, err) })?;
        if len > 0 {
            // SAFETY: copies datum bytes into `valcxt`.
            unsafe { ptr::copy_nonoverlapping(d as *const u8, copy, len) };
        }
        d = copy as usize;
        let aligned = maxalign(len as u64) as usize;
        k.hash_bytes += aligned;
        *key_bytes += aligned;
    }
    k.val.push(d);
    k.hash.push(h);
    k.nd += 1;
    k.slot[at as usize] = k.nd;
    Ok(k.nd)
}

#[derive(Copy, Clone)]
struct IdVal {
    id: u32,
    val: usize,
}

unsafe fn rank_of(
    rowcxt: *mut c_void,
    k: &RankKeyState,
    err: *mut SiftErrBuf,
) -> Result<(Vec<u32>, u32), SiftStatus> {
    if k.nd == 0 {
        return Ok((Vec::new(), 0));
    }
    let nd = k.nd as usize;
    let mut vals: Vec<IdVal> = Vec::with_capacity(nd);
    for i in 0..nd {
        vals.push(IdVal {
            id: (i as u32) + 1,
            val: k.val[i],
        });
    }
    let ssup = k.ssup;
    fallible_sort(&mut vals, &mut |a, b| {
        let mut c: c_int = 0;
        // SAFETY: compares distinct values inside `SIFT_HOST_TRY`.
        let st = unsafe { sift_apc_rank_apply_cmp(ssup, a.val, b.val, &mut c, err) };
        if st == SiftStatus::Ok { Ok(c) } else { Err(st) }
    })?;

    let mut rank = vec![0u32; nd + 1];
    let mut r = 0u32;
    for i in 0..nd {
        let bump = if i == 0 {
            true
        } else {
            let mut c: c_int = 0;
            // SAFETY: checks equality against previous distinct value.
            check_status(unsafe {
                sift_apc_rank_apply_cmp(ssup, vals[i - 1].val, vals[i].val, &mut c, err)
            })?;
            c != 0
        };
        if bump {
            r += 1;
        }
        rank[vals[i].id as usize] = r;
    }
    rank[0] = if k.nulls_first { 0 } else { r + 1 };
    // SAFETY: resets transient row context.
    unsafe { sift_apc_rank_cxt_reset(rowcxt) };
    Ok((rank, r))
}

#[derive(Copy, Clone)]
struct KeyPackMeta {
    kind: RankKeyKind,
    nulls_first: bool,
    null_bits: u8,
    val_bits: u8,
    min_r: u32,
    min_u: u64,
}

impl Default for KeyPackMeta {
    fn default() -> Self {
        Self {
            kind: RankKeyKind::Ranked,
            nulls_first: false,
            null_bits: 0,
            val_bits: 0,
            min_r: 0,
            min_u: 0,
        }
    }
}

#[inline]
fn meta_val(m: &KeyPackMeta, k: &RankKeyState, r: usize) -> (u64, u64) {
    if m.kind == RankKeyKind::Ranked {
        return (0, u64::from(k.ids[r] - m.min_r));
    }
    let nb = if m.null_bits != 0 {
        if rank_direct_isnull(k, r) {
            return (if m.nulls_first { 0 } else { 1 }, 0);
        }
        if m.nulls_first { 1 } else { 0 }
    } else {
        0
    };
    let v = if m.kind == RankKeyKind::DirectI32 {
        u64::from(k.u32_vals[r]) - m.min_u
    } else {
        k.u64_vals[r] - m.min_u
    };
    (nb, v)
}

unsafe fn rank_sort(st: &mut RankState, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    let n = st.nrows as usize;
    let nkeys = st.keys.len();
    let mut p = 0usize;
    while p < nkeys && st.keys[p].kind != RankKeyKind::Raw {
        p += 1;
    }
    st.prefix_keys = p as i32;
    st.ntie_groups = 0;

    let mut meta = [KeyPackMeta::default(); RANK_MAX_KEYS];
    let mut prefix_bits = 0usize;

    for (i, m) in meta.iter_mut().enumerate().take(nkeys) {
        if st.keys[i].kind != RankKeyKind::Ranked {
            continue;
        }
        // SAFETY: computes dense ranks for key `i`.
        let (rank, max_rank) = unsafe { rank_of(st.rowcxt, &st.keys[i], err) }?;
        if !rank.is_empty() {
            let ids = &mut st.keys[i].ids;
            for (r, id) in ids.iter_mut().take(n).enumerate() {
                if (r & 4095) == 0 {
                    // SAFETY: checks interrupts.
                    check_status(unsafe { sift_host_check_interrupts(err) })?;
                }
                *id = rank[*id as usize];
            }
        }
        // SAFETY: releases interning hash table.
        unsafe { rank_free_hash(&mut st.key_bytes, &mut st.keys[i]) };
        if i < p {
            let (min_r, max_r) = if max_rank > 0 {
                let k = &st.keys[i];
                let mn = if k.has_null && k.nulls_first { 0 } else { 1 };
                let mx = if k.has_null && !k.nulls_first {
                    max_rank + 1
                } else {
                    max_rank
                };
                (mn, mx)
            } else {
                (0, 0)
            };
            let span = max_r - min_r;
            m.kind = RankKeyKind::Ranked;
            m.min_r = min_r;
            m.val_bits = rank_bit_width_u32(span);
            prefix_bits += usize::from(m.val_bits);
        }
    }

    for (k, m) in st.keys.iter().zip(meta.iter_mut()).take(p) {
        if k.kind == RankKeyKind::Ranked {
            continue;
        }
        m.kind = k.kind;
        m.nulls_first = k.nulls_first;
        m.min_u = k.min_u;
        if k.has_val {
            let range = k.max_u - k.min_u;
            m.null_bits = u8::from(k.has_null);
            m.val_bits = rank_bit_width_u64(range);
            prefix_bits += usize::from(m.null_bits) + usize::from(m.val_bits);
        }
    }

    st.perm.clear();
    let mut pk: Option<Vec<PackedRow>> = None;
    let mut pk128: Option<Vec<PackedRow128>> = None;

    let check_int = |r: usize| -> Result<(), SiftStatus> {
        if (r & 4095) == 0 {
            // SAFETY: checks interrupts.
            check_status(unsafe { sift_host_check_interrupts(err) })?;
        }
        Ok(())
    };

    if prefix_bits <= 64 {
        let mut rows = Vec::with_capacity(n);
        for r in 0..n {
            check_int(r)?;
            let mut key = 0u64;
            for (m, k) in meta.iter().zip(st.keys.iter()).take(p) {
                let (nb, v) = meta_val(m, k, r);
                rank_pack64_push(&mut key, m.null_bits, nb);
                rank_pack64_push(&mut key, m.val_bits, v);
            }
            rows.push(PackedRow { key, row: r as u32 });
        }
        rank_lsd_radix_sort_64(&mut rows);
        st.perm.extend(rows.iter().map(|x| x.row));
        pk = Some(rows);
    } else if prefix_bits <= 128 {
        let mut rows = Vec::with_capacity(n);
        for r in 0..n {
            check_int(r)?;
            let mut hi = 0u64;
            let mut lo = 0u64;
            for (m, k) in meta.iter().zip(st.keys.iter()).take(p) {
                let (nb, v) = meta_val(m, k, r);
                rank_pack128_push(&mut hi, &mut lo, m.null_bits, nb);
                rank_pack128_push(&mut hi, &mut lo, m.val_bits, v);
            }
            rows.push(PackedRow128 {
                hi,
                lo,
                row: r as u32,
            });
        }
        rank_lsd_radix_sort_128(&mut rows);
        st.perm.extend(rows.iter().map(|x| x.row));
        pk128 = Some(rows);
    } else {
        // SAFETY: sorts permutation via prefix key comparison.
        unsafe { rank_prefix_sort(st, p, err) }?;
    }

    if p < nkeys {
        // SAFETY: runs Phase 2 tie-group tail sort.
        unsafe { rank_tie_sort(st, p, pk.as_deref(), pk128.as_deref(), err) }?;
    }

    drop(pk);
    drop(pk128);
    for k in &mut st.keys {
        k.ids = Vec::new();
        k.u32_vals = Vec::new();
        k.u64_vals = Vec::new();
        k.nullbits = Vec::new();
        st.bytes = st.bytes.saturating_sub(k.row_bytes);
        k.row_bytes = 0;
    }
    st.mem = st.bytes + st.key_bytes + n * size_of::<u32>();
    st.current = 0;
    st.eof = false;
    Ok(())
}

pub(crate) unsafe fn rank_free(st: &mut RankState) {
    for k in &mut st.keys {
        // SAFETY: resets key context and buffers.
        unsafe { rank_key_reset(k) };
    }
    if !st.tupcxt.is_null() {
        // SAFETY: resets bump tuple context.
        unsafe { sift_apc_rank_cxt_reset(st.tupcxt) };
    }
    // SAFETY: resets pass context.
    unsafe { sift_apc_rank_cxt_reset(st.cxt) };
    st.tups.clear();
    st.perm.clear();
    st.nrows = 0;
    st.cap = 0;
    st.bytes = 0;
    st.key_bytes = 0;
    st.prefix_keys = 0;
    st.ntie_groups = 0;
}

unsafe fn rank_to_bsort(
    st: &mut RankState,
    why_code: u8,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let nkeys = st.keys.len();
    let mut atts = [0i16; RANK_MAX_KEYS];
    let mut ops = [0u32; RANK_MAX_KEYS];
    let mut colls = [0u32; RANK_MAX_KEYS];
    let mut nfs = [false; RANK_MAX_KEYS];
    for i in 0..nkeys {
        atts[i] = st.keys[i].att;
        ops[i] = st.keys[i].sortop;
        colls[i] = st.keys[i].collation;
        nfs[i] = st.keys[i].nulls_first;
    }
    let mut ts: *mut CSiftBlockSort = ptr::null_mut();
    // SAFETY: queries PG `work_mem` and initializes fallback SiftBlockSort in Rust.
    let budget = unsafe { sift_apc_rank_work_mem_bytes() as u64 };
    // SAFETY: initializes fallback block sort.
    check_status(unsafe {
        sift_rs_bsort_begin_tuple(
            st.pcxt,
            st.desc,
            nkeys as c_int,
            atts.as_ptr(),
            ops.as_ptr(),
            colls.as_ptr(),
            nfs.as_ptr(),
            budget,
            -1,
            st.random,
            &mut ts,
            err,
        )
    })?;
    for &tup in st.tups.iter().take(st.nrows as usize) {
        // SAFETY: loads buffered tuple into `scan_slot` and inserts into block sort.
        unsafe { sift_apc_rank_store_tuple(st.scan_slot, tup) };
        // SAFETY: puts tuple into `ts`.
        let st_put = unsafe { sift_rs_bsort_put_slot(ts, st.scan_slot, err) };
        if st_put != SiftStatus::Ok {
            // SAFETY: clears slot and frees fallback block sort on error.
            unsafe {
                sift_apc_rank_clear_slot(st.scan_slot);
                super::bsort::sift_bsort_end(ts);
            }
            return Err(st_put);
        }
    }
    // SAFETY: clears temporary slot after draining buffered tuples.
    unsafe { sift_apc_rank_clear_slot(st.scan_slot) };
    st.ts = ts;
    st.why_code = why_code;
    // SAFETY: releases rank buffers now owned by block sort.
    unsafe { rank_free(st) };
    Ok(())
}

unsafe fn rank_put(
    st: &mut RankState,
    tup: *mut u8,
    tup_len: u32,
    vals: &[usize],
    nulls: &[bool],
    max_rows: u64,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let row = st.nrows as usize;
    if row == st.cap {
        let old_cap = st.cap;
        let grown = if old_cap != 0 { old_cap * 2 } else { 1024 };
        let ncap = (max_rows as usize).min(grown);
        let delta = ncap - old_cap;
        st.tups.reserve(delta);
        st.bytes += delta * size_of::<*mut u8>();
        for k in &mut st.keys {
            match k.kind {
                RankKeyKind::Ranked => {
                    k.ids.resize(ncap, 0);
                    k.row_bytes += delta * size_of::<u32>();
                    st.bytes += delta * size_of::<u32>();
                }
                RankKeyKind::DirectI32 => {
                    k.u32_vals.resize(ncap, 0);
                    k.row_bytes += delta * size_of::<u32>();
                    st.bytes += delta * size_of::<u32>();
                }
                RankKeyKind::DirectI64 | RankKeyKind::DirectU64 => {
                    k.u64_vals.resize(ncap, 0);
                    k.row_bytes += delta * size_of::<u64>();
                    st.bytes += delta * size_of::<u64>();
                }
                RankKeyKind::Raw => {}
            }
            if !k.nullbits.is_empty() {
                let old_w = old_cap.div_ceil(64);
                let new_w = ncap.div_ceil(64);
                if new_w > old_w {
                    k.nullbits.resize(new_w, 0);
                    let add_b = (new_w - old_w) * size_of::<u64>();
                    k.row_bytes += add_b;
                    st.bytes += add_b;
                }
            }
        }
        st.cap = ncap;
    }
    st.tups.push(tup);
    st.bytes += maxalign(u64::from(tup_len)) as usize;

    let cxt = st.cxt;
    let rowcxt = st.rowcxt;
    let cap = st.cap;
    for i in 0..st.keys.len() {
        let isnull = nulls[i];
        let d = vals[i];
        let kind = st.keys[i].kind;
        if kind == RankKeyKind::Ranked {
            if isnull {
                st.keys[i].has_null = true;
                st.keys[i].ids[row] = 0;
            } else {
                // SAFETY: interns datum into key `i`'s hash table.
                let id = unsafe {
                    rank_intern(cxt, rowcxt, &mut st.key_bytes, &mut st.keys[i], d, err)
                }?;
                st.keys[i].ids[row] = id;
            }
        } else if kind != RankKeyKind::Raw {
            rank_direct_put(&mut st.bytes, cap, &mut st.keys[i], row, d, isnull);
        }
    }
    st.nrows += 1;
    // SAFETY: resets per-row scratch context.
    unsafe { sift_apc_rank_cxt_reset(st.rowcxt) };
    Ok(())
}

unsafe fn rank_is_sorted(st: &RankState, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    for k in &st.keys {
        if k.kind == RankKeyKind::Raw {
            return Ok(false);
        }
    }
    for r in 1..(st.nrows as usize) {
        for k in &st.keys {
            let c = if k.kind == RankKeyKind::Ranked {
                let ia = k.ids[r - 1];
                let ib = k.ids[r];
                if ia == ib {
                    continue;
                }
                if ia == 0 {
                    if k.nulls_first { -1 } else { 1 }
                } else if ib == 0 {
                    if k.nulls_first { 1 } else { -1 }
                } else {
                    let mut cmp: c_int = 0;
                    // SAFETY: compares interned datums inside `SIFT_HOST_TRY`.
                    check_status(unsafe {
                        sift_apc_rank_apply_cmp(
                            k.ssup,
                            k.val[(ia - 1) as usize],
                            k.val[(ib - 1) as usize],
                            &mut cmp,
                            err,
                        )
                    })?;
                    cmp
                }
            } else {
                rank_cmp_direct(k, r - 1, r)
            };
            if c < 0 {
                break;
            }
            if c > 0 {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(crate) unsafe fn rank_fill(st: &mut RankState, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    let nkeys = st.keys.len();
    let row_width = size_of::<PackedRow128>()
        .max(size_of::<IdVal>())
        .max(nkeys * size_of::<u32>());
    let max_rows = (MAX_ALLOC_SIZE / row_width - 1) as u64;
    let mut sample = RANK_SAMPLE;
    let mut maxatt = 0i16;
    let mut atts = [0i16; RANK_MAX_KEYS];
    for (i, k) in st.keys.iter().enumerate() {
        atts[i] = k.att;
        if k.att > maxatt {
            maxatt = k.att;
        }
    }
    // SAFETY: queries PG `work_mem`.
    let work_bytes = unsafe { sift_apc_rank_work_mem_bytes() };

    loop {
        let mut tup: *mut u8 = ptr::null_mut();
        let mut tup_len = 0u32;
        let mut vals = [0usize; RANK_MAX_KEYS];
        let mut nulls = [false; RANK_MAX_KEYS];
        let mut got_row = false;
        // SAFETY: fetches next tuple from child node inside `SIFT_HOST_TRY`.
        check_status(unsafe {
            sift_apc_rank_exec_child(
                st.child,
                maxatt,
                st.tupcxt,
                st.ts,
                nkeys as c_int,
                atts.as_ptr(),
                &mut tup,
                &mut tup_len,
                vals.as_mut_ptr(),
                nulls.as_mut_ptr(),
                &mut got_row,
                err,
            )
        })?;
        if !got_row {
            break;
        }
        // SAFETY: checks interrupts.
        check_status(unsafe { sift_host_check_interrupts(err) })?;
        if !st.ts.is_null() {
            continue;
        }
        // SAFETY: records tuple and extracts keys.
        unsafe {
            rank_put(
                st,
                tup,
                tup_len,
                &vals[..nkeys],
                &nulls[..nkeys],
                max_rows,
                err,
            )
        }?;
        if st.bytes + st.key_bytes > work_bytes || st.nrows >= max_rows {
            // SAFETY: falls back to external block sort.
            unsafe { rank_to_bsort(st, 1, err) }?;
        } else if st.nrows == sample {
            // SAFETY: checks cardinality of ranked keys.
            unsafe { rank_demote_varied(st) };
            if st.keys[0].kind == RankKeyKind::Raw {
                // SAFETY: falls back to block sort when leading key is raw.
                unsafe { rank_to_bsort(st, 2, err) }?;
            }
            sample = sample.saturating_mul(2);
        }
    }

    if !st.ts.is_null() {
        // SAFETY: finishes fallback block sort.
        check_status(unsafe { sift_rs_bsort_finish(st.ts, err) })?;
    } else if st.nrows <= 1 {
        st.perm.clear();
        if st.nrows == 1 {
            st.perm.push(0);
        }
        st.prefix_keys = nkeys as i32;
        st.ntie_groups = 0;
        st.mem = st.bytes + st.key_bytes + if st.nrows != 0 { size_of::<u32>() } else { 0 };
        st.current = 0;
        st.eof = false;
    } else if
    // SAFETY: checks if input was already sorted.
    unsafe { rank_is_sorted(st, err) }? {
        let n = st.nrows as usize;
        st.perm = (0..(n as u32)).collect();
        st.prefix_keys = nkeys as i32;
        st.ntie_groups = 0;
        st.mem = st.bytes + st.key_bytes + n * size_of::<u32>();
        st.current = 0;
        st.eof = false;
        // SAFETY: increments preagg rank-sort-skip rstat.
        unsafe { sift_apc_rank_rstat_skip() };
    } else {
        // SAFETY: demotes varied keys before final sort.
        unsafe { rank_demote_varied(st) };
        if st.keys[0].kind == RankKeyKind::Raw {
            // SAFETY: falls back to block sort.
            unsafe { rank_to_bsort(st, 2, err) }?;
            // SAFETY: finishes fallback block sort.
            check_status(unsafe { sift_rs_bsort_finish(st.ts, err) })?;
        } else {
            // SAFETY: executes hybrid value-rank radix sort + tie-group sort.
            unsafe { rank_sort(st, err) }?;
        }
    }
    st.done = true;
    Ok(())
}
