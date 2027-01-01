use super::bsort::OwnedBlockSort;
use super::host::{
    sift_apc_rank_apply_cmp, sift_apc_rank_clear_slot, sift_apc_rank_cxt_reset, sift_apc_rank_detoast,
    sift_apc_rank_exec_child, sift_apc_rank_rstat_skip, sift_apc_rank_store_tuple, work_mem_bytes,
};
use super::rank_tail::{
    datum_raw_bytes, rank_cmp_direct, rank_demote_varied, rank_direct_isnull, rank_direct_put, rank_free_hash,
    rank_prefix_sort, rank_tie_sort, varlena_is_extended, varlena_slice_eq, varlena_slice_payload,
};
use crate::abi::consts::MAX_ALLOC_SIZE;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostSlot, PgTupleDesc};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtRef, check_interrupts};
use sift_pg_sys::pg::{PlanState, SortSupportData};
use sift_planner::fallible_sort::fallible_sort;
use sift_planner::sort_layout::{
    PackedRow, PackedRow128, RANK_MAX_KEYS, RANK_SAMPLE, RankKeyKind, maxalign, rank_bit_width_u32, rank_bit_width_u64,
    rank_hash_bytes, rank_hash_u64, rank_lsd_radix_sort_64, rank_lsd_radix_sort_128, rank_mask_byval, rank_pack64_push,
    rank_pack128_push,
};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRankKeyInit {
    pub att: i16,
    pub typlen: i16,
    pub sortop: u32,
    pub collation: u32,
    pub init_kind: u32,
    pub nulls_first: bool,
    pub reverse: bool,
    pub byval: bool,
    pub ssup: *mut c_void,
}

#[derive(Debug)]
pub struct RankKeyState<'cx> {
    pub att: i16,
    pub sortop: u32,
    pub collation: u32,
    pub nulls_first: bool,
    pub reverse: bool,
    pub typlen: i16,
    pub byval: bool,
    pub ssup: PgRef<'cx, SortSupportData>,
    pub init_kind: RankKeyKind,
    pub kind: RankKeyKind,
    pub slot: Vec<u32>,
    pub mask: u32,
    pub val_u64: Vec<u64>,
    pub val_arena: Vec<u8>,
    pub val_spans: Vec<(usize, usize)>,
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

impl RankKeyState<'_> {
    #[inline]
    pub(super) fn bytes_at(&self, idx: usize) -> &[u8] {
        let (off, len) = self.val_spans[idx];
        &self.val_arena[off..off + len]
    }

    #[inline]
    pub(super) fn datum_at(&self, idx: usize) -> usize {
        if self.byval { self.val_u64[idx] as usize } else { self.val_arena[self.val_spans[idx].0..].as_ptr() as usize }
    }
}

#[derive(Debug)]
pub struct RankState<'cx> {
    pub keys: Vec<RankKeyState<'cx>>,
    pub parent: McxtRef<'cx>,
    pub cxt: McxtRef<'cx>,
    pub tupcxt: McxtRef<'cx>,
    pub rowcxt: McxtRef<'cx>,
    pub desc: &'cx PgTupleDesc,
    pub child: PgRef<'cx, PlanState>,
    pub scan_slot: &'cx HostSlot,
    pub tups: Vec<PgRef<'cx, u8>>,
    pub nrows: u64,
    pub cap: usize,
    pub bytes: usize,
    pub key_bytes: usize,
    pub perm: Vec<u32>,
    pub prefix_keys: i32,
    pub ntie_groups: u64,
    pub done: bool,
    pub(super) ts: Option<OwnedBlockSort<'cx>>,
    pub why_code: u8, // 0 = none, 1 = "memory", 2 = "distinct values"
    pub random: bool,
    pub current: u64,
    pub eof: bool,
    pub mark: u64,
    pub mark_eof: bool,
    pub mem: usize,
}

pub fn kind_from_u32(v: u32) -> RankKeyKind {
    match v {
        1 => RankKeyKind::DirectI32,
        2 => RankKeyKind::DirectI64,
        3 => RankKeyKind::DirectU64,
        4 => RankKeyKind::Raw,
        _ => RankKeyKind::Ranked,
    }
}

fn rank_key_reset(k: &mut RankKeyState<'_>) {
    k.kind = k.init_kind;
    k.slot = Vec::new();
    k.val_u64 = Vec::new();
    k.val_arena = Vec::new();
    k.val_spans = Vec::new();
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

#[inline]
fn rank_same_bytes(typlen: i16, a: &[u8], b: &[u8]) -> bool {
    if typlen == -1 { varlena_slice_eq(a, b) } else { a == b }
}

#[inline]
fn rank_hash_key_bytes(typlen: i16, raw: &[u8]) -> u32 {
    rank_hash_bytes(if typlen == -1 { varlena_slice_payload(raw) } else { raw })
}

fn rank_key_grow(key_bytes: &mut usize, k: &mut RankKeyState<'_>) {
    let ncap = if k.cap != 0 { k.cap * 2 } else { 64 };
    let nmask = ncap * 2 - 1;
    let added = ((ncap - k.cap) as usize) * (size_of::<usize>() + 3 * size_of::<u32>());
    let mut nslot = vec![0u32; (nmask + 1) as usize];
    if k.byval {
        k.val_u64.reserve((ncap as usize).saturating_sub(k.val_u64.len()));
    } else {
        k.val_spans.reserve((ncap as usize).saturating_sub(k.val_spans.len()));
    }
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
    rowcxt: McxtRef<'_>,
    key_bytes: &mut usize,
    k: &mut RankKeyState<'_>,
    mut d: usize,
) -> Result<u32, SiftError> {
    if k.byval {
        let val = rank_mask_byval(k.typlen, d as u64);
        let h = rank_hash_u64(val);
        if k.nd.saturating_mul(2) >= k.cap {
            rank_key_grow(key_bytes, k);
        }
        let mut at = h & k.mask;
        while k.slot[at as usize] != 0 {
            let i = (k.slot[at as usize] - 1) as usize;
            if k.hash[i] == h && k.val_u64[i] == val {
                return Ok((i as u32) + 1);
            }
            at = (at + 1) & k.mask;
        }
        k.val_u64.push(val);
        k.hash.push(h);
        k.nd += 1;
        k.slot[at as usize] = k.nd;
        return Ok(k.nd);
    }
    // SAFETY: `rowcxt` is live and `d` is a valid non-null pass-by-reference Datum of type `k.typlen`.
    let raw = unsafe {
        if k.typlen == -1 && varlena_is_extended(*(d as *const u8)) {
            host_result!(sift_apc_rank_detoast(rowcxt.as_ptr(), d, &mut d))?;
        }
        datum_raw_bytes(k.typlen, &d)
    };
    let h = rank_hash_key_bytes(k.typlen, raw);
    if k.nd.saturating_mul(2) >= k.cap {
        rank_key_grow(key_bytes, k);
    }
    let mut at = h & k.mask;
    while k.slot[at as usize] != 0 {
        let i = (k.slot[at as usize] - 1) as usize;
        if k.hash[i] == h && rank_same_bytes(k.typlen, k.bytes_at(i), raw) {
            return Ok((i as u32) + 1);
        }
        at = (at + 1) & k.mask;
    }
    let aligned = maxalign(raw.len() as u64) as usize;
    if k.val_arena.is_empty() {
        k.val_arena.reserve(aligned.max(64));
    }
    let off = k.val_arena.len();
    k.val_arena.extend_from_slice(raw);
    k.val_arena.resize(off + aligned, 0);
    k.val_spans.push((off, raw.len()));
    k.hash_bytes += aligned;
    *key_bytes += aligned;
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

unsafe fn rank_of(rowcxt: McxtRef<'_>, k: &RankKeyState<'_>) -> Result<(Vec<u32>, u32), SiftError> {
    if k.nd == 0 {
        return Ok((Vec::new(), 0));
    }
    let nd = k.nd as usize;
    let mut vals: Vec<IdVal> = (0..nd).map(|i| IdVal { id: (i as u32) + 1, val: k.datum_at(i) }).collect();
    let ssup = k.ssup.as_ptr();
    // SAFETY: `ssup` and `rowcxt` are live; `vals` datums borrow `k` for the duration of `rank_of`.
    unsafe {
        fallible_sort(&mut vals, &mut |a, b| -> Result<i32, SiftError> {
            let mut c: c_int = 0;
            host_result!(sift_apc_rank_apply_cmp(ssup, a.val, b.val, &mut c))?;
            Ok(c)
        })?;
        let mut rank = vec![0u32; nd + 1];
        let mut r = 0u32;
        for i in 0..nd {
            let bump = if i == 0 {
                true
            } else {
                let mut c: c_int = 0;
                host_result!(sift_apc_rank_apply_cmp(ssup, vals[i - 1].val, vals[i].val, &mut c))?;
                c != 0
            };
            if bump {
                r += 1;
            }
            rank[vals[i].id as usize] = r;
        }
        rank[0] = if k.nulls_first { 0 } else { r + 1 };
        sift_apc_rank_cxt_reset(rowcxt.as_ptr());
        Ok((rank, r))
    }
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
        Self { kind: RankKeyKind::Ranked, nulls_first: false, null_bits: 0, val_bits: 0, min_r: 0, min_u: 0 }
    }
}

#[inline]
fn meta_val(m: &KeyPackMeta, k: &RankKeyState<'_>, r: usize) -> (u64, u64) {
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
    let v = if m.kind == RankKeyKind::DirectI32 { u64::from(k.u32_vals[r]) - m.min_u } else { k.u64_vals[r] - m.min_u };
    (nb, v)
}

unsafe fn rank_sort(st: &mut RankState<'_>) -> Result<(), SiftError> {
    let (n, nkeys) = (st.nrows as usize, st.keys.len());
    let p = st.keys.iter().position(|k| k.kind == RankKeyKind::Raw).unwrap_or(nkeys);
    st.prefix_keys = p as i32;
    st.ntie_groups = 0;
    let mut meta = [KeyPackMeta::default(); RANK_MAX_KEYS];
    let mut prefix_bits = 0usize;
    for (i, m) in meta.iter_mut().enumerate().take(nkeys) {
        if st.keys[i].kind != RankKeyKind::Ranked {
            continue;
        }
        // SAFETY: `st.rowcxt` and `st.keys[i].ssup` are live PG handles.
        let (rank, max_rank) = unsafe { rank_of(st.rowcxt, &st.keys[i]) }?;
        if !rank.is_empty() {
            for (r, id) in st.keys[i].ids.iter_mut().take(n).enumerate() {
                if (r & 4095) == 0 {
                    check_interrupts()?;
                }
                *id = rank[*id as usize];
            }
        }
        rank_free_hash(&mut st.key_bytes, &mut st.keys[i]);
        if i < p {
            let (min_r, max_r) = if max_rank > 0 {
                let k = &st.keys[i];
                let mn = if k.has_null && k.nulls_first { 0 } else { 1 };
                let mx = if k.has_null && !k.nulls_first { max_rank + 1 } else { max_rank };
                (mn, mx)
            } else {
                (0, 0)
            };
            m.kind = RankKeyKind::Ranked;
            m.min_r = min_r;
            m.val_bits = rank_bit_width_u32(max_r - min_r);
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
            m.null_bits = u8::from(k.has_null);
            m.val_bits = rank_bit_width_u64(k.max_u - k.min_u);
            prefix_bits += usize::from(m.null_bits) + usize::from(m.val_bits);
        }
    }
    st.perm.clear();
    let (mut pk, mut pk128): (Option<Vec<PackedRow>>, Option<Vec<PackedRow128>>) = (None, None);
    let check_int = |r: usize| if (r & 4095) == 0 { check_interrupts() } else { Ok(()) };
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
            let (mut hi, mut lo) = (0u64, 0u64);
            for (m, k) in meta.iter().zip(st.keys.iter()).take(p) {
                let (nb, v) = meta_val(m, k, r);
                rank_pack128_push(&mut hi, &mut lo, m.null_bits, nb);
                rank_pack128_push(&mut hi, &mut lo, m.val_bits, v);
            }
            rows.push(PackedRow128 { hi, lo, row: r as u32 });
        }
        rank_lsd_radix_sort_128(&mut rows);
        st.perm.extend(rows.iter().map(|x| x.row));
        pk128 = Some(rows);
    } else {
        rank_prefix_sort(st, p)?;
    }
    if p < nkeys {
        // SAFETY: `st` holds live PG contexts, tuple descriptor, and MinimalTuple pointers.
        unsafe { rank_tie_sort(st, p, pk.as_deref(), pk128.as_deref()) }?;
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

pub unsafe fn rank_free(st: &mut RankState<'_>) {
    for k in &mut st.keys {
        rank_key_reset(k);
    }
    // SAFETY: `st.tupcxt` and `st.cxt` are live PG memory contexts owned by the rank node.
    unsafe {
        sift_apc_rank_cxt_reset(st.tupcxt.as_ptr());
        sift_apc_rank_cxt_reset(st.cxt.as_ptr());
    }
    st.tups.clear();
    st.perm.clear();
    st.nrows = 0;
    st.cap = 0;
    st.bytes = 0;
    st.key_bytes = 0;
    st.prefix_keys = 0;
    st.ntie_groups = 0;
}

unsafe fn rank_to_bsort(st: &mut RankState<'_>, why_code: u8) -> Result<(), SiftError> {
    let nkeys = st.keys.len();
    let (mut atts, mut ops, mut colls, mut nfs) =
        ([0i16; RANK_MAX_KEYS], [0u32; RANK_MAX_KEYS], [0u32; RANK_MAX_KEYS], [false; RANK_MAX_KEYS]);
    for i in 0..nkeys {
        atts[i] = st.keys[i].att;
        ops[i] = st.keys[i].sortop;
        colls[i] = st.keys[i].collation;
        nfs[i] = st.keys[i].nulls_first;
    }
    let budget = work_mem_bytes() as u64;
    // SAFETY: `st` holds live PG handles, tuple descriptor, scan_slot, and MinimalTuples in `st.tupcxt`.
    unsafe {
        let mut ts = OwnedBlockSort::begin_tuple(
            st.parent,
            st.desc,
            &atts[..nkeys],
            &ops[..nkeys],
            &colls[..nkeys],
            &nfs[..nkeys],
            budget,
            -1,
            st.random,
        )?;
        for &tup in st.tups.iter().take(st.nrows as usize) {
            sift_apc_rank_store_tuple(st.scan_slot.as_ptr(), tup.as_ptr());
            if let Err(e) = ts.get_mut().and_then(|s| s.put_slot(st.scan_slot)) {
                sift_apc_rank_clear_slot(st.scan_slot.as_ptr());
                ts.end();
                return Err(e);
            }
        }
        sift_apc_rank_clear_slot(st.scan_slot.as_ptr());
        st.ts = Some(ts);
        st.why_code = why_code;
        rank_free(st);
        Ok(())
    }
}

unsafe fn rank_put<'cx>(
    st: &mut RankState<'cx>,
    tup: PgRef<'cx, u8>,
    tup_len: u32,
    vals: &[usize],
    nulls: &[bool],
    max_rows: u64,
) -> Result<(), SiftError> {
    let row = st.nrows as usize;
    if row == st.cap {
        let old_cap = st.cap;
        let ncap = (max_rows as usize).min(if old_cap != 0 { old_cap * 2 } else { 1024 });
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
                let (old_w, new_w) = (old_cap.div_ceil(64), ncap.div_ceil(64));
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
    let (rowcxt, cap) = (st.rowcxt, st.cap);
    // SAFETY: `rowcxt` is a live per-row scratch context and `vals` hold valid Datums for each key.
    unsafe {
        for i in 0..st.keys.len() {
            let (isnull, d, kind) = (nulls[i], vals[i], st.keys[i].kind);
            if kind == RankKeyKind::Ranked {
                if isnull {
                    st.keys[i].has_null = true;
                    st.keys[i].ids[row] = 0;
                } else {
                    st.keys[i].ids[row] = rank_intern(rowcxt, &mut st.key_bytes, &mut st.keys[i], d)?;
                }
            } else if kind != RankKeyKind::Raw {
                rank_direct_put(&mut st.bytes, cap, &mut st.keys[i], row, d, isnull);
            }
        }
        st.nrows += 1;
        sift_apc_rank_cxt_reset(rowcxt.as_ptr());
    }
    Ok(())
}

unsafe fn rank_is_sorted(st: &RankState<'_>) -> Result<bool, SiftError> {
    if st.keys.iter().any(|k| k.kind == RankKeyKind::Raw) {
        return Ok(false);
    }
    for r in 1..(st.nrows as usize) {
        for k in &st.keys {
            let c = if k.kind == RankKeyKind::Ranked {
                let (ia, ib) = (k.ids[r - 1], k.ids[r]);
                if ia == ib {
                    continue;
                }
                if ia == 0 {
                    if k.nulls_first { -1 } else { 1 }
                } else if ib == 0 {
                    if k.nulls_first { 1 } else { -1 }
                } else {
                    let mut cmp: c_int = 0;
                    // SAFETY: `k.ssup` is live and `datum_at` borrows `k` for the call.
                    unsafe {
                        host_result!(sift_apc_rank_apply_cmp(
                            k.ssup.as_ptr(),
                            k.datum_at((ia - 1) as usize),
                            k.datum_at((ib - 1) as usize),
                            &mut cmp,
                        ))?;
                    }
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

pub unsafe fn rank_fill(st: &mut RankState<'_>) -> Result<(), SiftError> {
    let nkeys = st.keys.len();
    let row_width = size_of::<PackedRow128>().max(size_of::<IdVal>()).max(nkeys * size_of::<u32>());
    let max_rows = (MAX_ALLOC_SIZE / row_width - 1) as u64;
    let (mut sample, mut maxatt, mut atts) = (RANK_SAMPLE, 0i16, [0i16; RANK_MAX_KEYS]);
    for (i, k) in st.keys.iter().enumerate() {
        atts[i] = k.att;
        maxatt = maxatt.max(k.att);
    }
    let work_bytes = work_mem_bytes();
    // SAFETY: `st` holds live PG handles from `sift_tgv_rank_begin`.
    unsafe {
        loop {
            let (mut tup, mut tup_len, mut got_row) = (ptr::null_mut(), 0u32, false);
            let (mut vals, mut nulls) = ([0usize; RANK_MAX_KEYS], [false; RANK_MAX_KEYS]);
            let ts_ptr = st.ts.as_ref().map_or(ptr::null_mut(), |s| s.handle().as_ptr());
            host_result!(sift_apc_rank_exec_child(
                st.child.as_ptr(),
                maxatt,
                st.tupcxt.as_ptr(),
                ts_ptr.cast(),
                nkeys as i32,
                atts.as_ptr(),
                &mut tup,
                &mut tup_len,
                vals.as_mut_ptr(),
                nulls.as_mut_ptr(),
                &mut got_row,
            ))?;
            if !got_row {
                break;
            }
            check_interrupts()?;
            if st.ts.is_some() {
                continue;
            }
            rank_put(st, sift_pg_base::pg::planner::live(tup)?, tup_len, &vals[..nkeys], &nulls[..nkeys], max_rows)?;
            if st.bytes + st.key_bytes > work_bytes || st.nrows >= max_rows {
                rank_to_bsort(st, 1)?;
            } else if st.nrows == sample {
                rank_demote_varied(st);
                if st.keys[0].kind == RankKeyKind::Raw {
                    rank_to_bsort(st, 2)?;
                }
                sample = sample.saturating_mul(2);
            }
        }
        if let Some(ts) = st.ts.as_mut() {
            ts.get_mut()?.finish()?;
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
        } else if rank_is_sorted(st)? {
            let n = st.nrows as usize;
            st.perm = (0..(n as u32)).collect();
            st.prefix_keys = nkeys as i32;
            st.ntie_groups = 0;
            st.mem = st.bytes + st.key_bytes + n * size_of::<u32>();
            st.current = 0;
            st.eof = false;
            sift_apc_rank_rstat_skip();
        } else {
            rank_demote_varied(st);
            if st.keys[0].kind == RankKeyKind::Raw {
                rank_to_bsort(st, 2)?;
                if let Some(ts) = st.ts.as_mut() {
                    ts.get_mut()?.finish()?;
                }
            } else {
                rank_sort(st)?;
            }
        }
        st.done = true;
        Ok(())
    }
}
