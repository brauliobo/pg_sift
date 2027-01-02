use super::bsort::{BsEntry, BsFirstKey};
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostSlot, PgTupleDesc};
use sift_host::SiftError;
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg;
use sift_planner::fallible_sort::fallible_introsort_stoppable;
use sift_planner::sort_layout::{BSORT_K0_NULL_FLAG, maxalign};

const BSORT_ALLOCSET_SMALL_MIN: usize = 0;
const BSORT_ALLOCSET_SMALL_INIT: usize = 1024;
const BSORT_ALLOCSET_SMALL_MAX: usize = 8192;

const BSORT_TEXT_LESS_OP: u32 = 664;
const BSORT_TEXT_GREATER_OP: u32 = 666;
const BSORT_BYTEA_LESS_OP: u32 = 1957;
const BSORT_BYTEA_GREATER_OP: u32 = 1959;
const BSORT_FLOAT8_LESS_OP: u32 = 672;
const BSORT_FLOAT8_GREATER_OP: u32 = 674;

pub(super) struct BsTupleCtx {
    cmp_cx: pg::MemoryContext,
    desc: pg::TupleDesc,
    nkeys: usize,
    first: usize,
    maxatt: c_int,
    attnos: Vec<i16>,
    ssup: Vec<pg::SortSupportData>,
    deform: *mut pg::TupleTableSlot,
    k0_byval: bool,
    k0_abbrev: bool,
    direct: bool,
    all_byval_rest: bool,
    byval: Vec<bool>,
    fast_key: Vec<u8>,
    cmp_ops: Cell<u32>,
}

impl core::fmt::Debug for BsTupleCtx {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("BsTupleCtx").field("nkeys", &self.nkeys).finish()
    }
}

impl Drop for BsTupleCtx {
    fn drop(&mut self) {
        // SAFETY: `deform` and `desc` were allocated in `init` and are still live until `cx` is deleted.
        unsafe {
            if !self.deform.is_null() {
                pg::ExecDropSingleTupleTableSlot(self.deform);
            }
            if !self.desc.is_null() {
                pg::FreeTupleDesc(self.desc);
            }
        }
    }
}

#[inline]
fn ssup_cmp_kind(ss: &pg::SortSupportData) -> u8 {
    let Some(f) = ss.comparator else {
        return 0;
    };
    if ptr::fn_addr_eq(
        f,
        pg::ssup_datum_int32_cmp as unsafe extern "C-unwind" fn(pg::Datum, pg::Datum, pg::SortSupport) -> c_int,
    ) {
        7
    } else if ptr::fn_addr_eq(
        f,
        pg::ssup_datum_signed_cmp as unsafe extern "C-unwind" fn(pg::Datum, pg::Datum, pg::SortSupport) -> c_int,
    ) {
        8
    } else if ptr::fn_addr_eq(
        f,
        pg::ssup_datum_unsigned_cmp as unsafe extern "C-unwind" fn(pg::Datum, pg::Datum, pg::SortSupport) -> c_int,
    ) {
        9
    } else {
        0
    }
}

#[inline]
fn cmp_f64_pg(fx: f64, fy: f64) -> c_int {
    if fx.is_nan() {
        return if fy.is_nan() { 0 } else { 1 };
    }
    if fy.is_nan() {
        return -1;
    }
    c_int::from(fx > fy) - c_int::from(fx < fy)
}

#[inline]
fn bsort_cmp_byval_fast(kind: u8, x: pg::Datum, y: pg::Datum) -> c_int {
    match kind {
        2 => cmp_f64_pg(f64::from_bits(x as u64), f64::from_bits(y as u64)),
        3 => cmp_f64_pg(f64::from(f32::from_bits(x as u32)), f64::from(f32::from_bits(y as u32))),
        4 => {
            let (ax, ay) = (x as i16, y as i16);
            c_int::from(ax > ay) - c_int::from(ax < ay)
        }
        _ => {
            let (ax, ay) = ((x & 0xff) != 0, (y & 0xff) != 0);
            c_int::from(ax > ay) - c_int::from(ax < ay)
        }
    }
}

#[inline]
unsafe fn bsort_inline_varlena<'a>(p: *const u8) -> Option<&'a [u8]> {
    // SAFETY: `p` points to a live varlena stored inside a minimal tuple in the sort arena.
    unsafe {
        let b = *p;
        if b == 0x01 {
            None
        } else if (b & 0x01) != 0 {
            let len = usize::from(b >> 1).saturating_sub(1);
            Some(core::slice::from_raw_parts(p.add(1), len))
        } else if (b & 0x03) == 0 {
            let hdr = p.cast::<u32>().read_unaligned();
            let len = ((hdr >> 2) as usize).saturating_sub(4);
            Some(core::slice::from_raw_parts(p.add(4), len))
        } else {
            None
        }
    }
}

#[inline]
unsafe fn apply_sort_abbrev_full_comparator(
    d1: pg::Datum,
    n1: bool,
    d2: pg::Datum,
    n2: bool,
    ssup: pg::SortSupport,
) -> c_int {
    // SAFETY: `ssup` is a live `SortSupportData` with `abbrev_full_comparator` set.
    unsafe {
        if n1 {
            if n2 {
                0
            } else if (*ssup).ssup_nulls_first {
                -1
            } else {
                1
            }
        } else if n2 {
            if (*ssup).ssup_nulls_first { 1 } else { -1 }
        } else {
            let mut c = match (*ssup).abbrev_full_comparator {
                Some(f) => f(d1, d2, ssup),
                None => 0,
            };
            if (*ssup).ssup_reverse {
                c = if c == i32::MIN { i32::MAX } else { -c };
            }
            c
        }
    }
}

impl BsTupleCtx {
    pub(super) fn init(
        mcx: *mut HostMemCtx,
        desc_in: *mut PgTupleDesc,
        attnos_in: &[i16],
        ops: &[u32],
        colls: &[u32],
        nfs: &[bool],
    ) -> Result<(Box<Self>, BsFirstKey), SiftError> {
        let nk = attnos_in.len();
        let mut ssup: Vec<pg::SortSupportData> = vec![
            // SAFETY: PG `SortSupportData` is zero-initialized before `PrepareSortSupportFromOrderingOp`.
            unsafe { core::mem::zeroed() };
            nk
        ];
        let mut fast_key = vec![0u8; nk];
        let mut byval = vec![false; nk];
        let mut key = BsFirstKey::default();

        // SAFETY: `mcx` and `desc_in` are live PG handles; slices all have length `nk`.
        let (cmp_cx, desc, deform, k0_byval, k0_abbrev, direct, first, maxatt, all_byval_rest) = unsafe {
            let mcx_pg = mcx.cast::<pg::MemoryContextData>();
            let (cmp_cx, desc) = pg_try_call(|| {
                let old = sift_pg_base::pg::mcxt_switch(mcx);
                let cmp_cx = pg::AllocSetContextCreateInternal(
                    mcx_pg,
                    c"sift block sort cmp".as_ptr(),
                    BSORT_ALLOCSET_SMALL_MIN,
                    BSORT_ALLOCSET_SMALL_INIT,
                    BSORT_ALLOCSET_SMALL_MAX,
                );
                let desc = pg::CreateTupleDescCopy(desc_in.cast());
                for k in 0..nk {
                    let ss = &mut ssup[k];
                    ss.ssup_cxt = mcx_pg;
                    ss.ssup_collation = colls[k];
                    ss.ssup_nulls_first = nfs[k];
                    ss.ssup_attno = attnos_in[k];
                    ss.abbreviate = k == 0;
                    pg::PrepareSortSupportFromOrderingOp(ops[k], ss);
                }
                sift_pg_base::pg::mcxt_switch(old);
                (cmp_cx, desc)
            })?;

            let mut k0_byval = false;
            let mut k0_abbrev = false;
            let mut direct = false;
            let mut first = 0usize;
            let mut maxatt = 0 as c_int;
            let mut all_byval_rest = false;
            let mut deform = ptr::null_mut();

            if nk > 0 {
                for k in 0..nk {
                    let op = ops[k];
                    let ss = &ssup[k];
                    let is_text = op == BSORT_TEXT_LESS_OP || op == BSORT_TEXT_GREATER_OP;
                    let c_coll =
                        is_text && ss.ssup_collation != 0 && crate::plan::host::pg::collate_is_c(ss.ssup_collation)?;
                    fast_key[k] = if c_coll || op == BSORT_BYTEA_LESS_OP || op == BSORT_BYTEA_GREATER_OP {
                        1
                    } else if op == BSORT_FLOAT8_LESS_OP || op == BSORT_FLOAT8_GREATER_OP {
                        2
                    } else if op == 622 || op == 623 {
                        3
                    } else if op == 95 || op == 520 {
                        4
                    } else if op == 58 || op == 59 {
                        5
                    } else if is_text {
                        6
                    } else {
                        0
                    };
                    if ss.ssup_reverse {
                        fast_key[k] |= 0x80;
                    }
                }
                let ss0 = &ssup[0];
                k0_byval = (*pg::TupleDescAttr(desc, (attnos_in[0] - 1) as usize)).attbyval;
                k0_abbrev = ss0.abbrev_converter.is_some() && ss0.abbrev_full_comparator.is_some();
                if k0_abbrev || k0_byval {
                    let k0_kind = ssup_cmp_kind(ss0);
                    key.i32_key = k0_kind == 7;
                    key.i64_key = k0_kind == 8;
                    key.unsigned_key = k0_kind == 9;
                    key.reverse = ss0.ssup_reverse;
                    key.nulls_first = ss0.ssup_nulls_first;
                    key.abbreviated = k0_abbrev;
                    key.single = nk == 1;
                    direct = key.i32_key || key.i64_key || key.unsigned_key;
                }
                first = usize::from(k0_byval && !k0_abbrev);
                all_byval_rest = !k0_abbrev;
                for k in first..nk {
                    maxatt = maxatt.max(c_int::from(attnos_in[k]));
                    byval[k] = (*pg::TupleDescAttr(desc, (attnos_in[k] - 1) as usize)).attbyval;
                    all_byval_rest &= byval[k];
                    if (fast_key[k] & 0x0F) == 0 && byval[k] && !(k == 0 && k0_abbrev) {
                        fast_key[k] |= ssup_cmp_kind(&ssup[k]);
                    }
                }
                if maxatt > 0 {
                    deform = pg_try_call(|| {
                        let old = sift_pg_base::pg::mcxt_switch(mcx);
                        let slot = pg::MakeSingleTupleTableSlot(desc, &raw const pg::TTSOpsMinimalTuple);
                        sift_pg_base::pg::mcxt_switch(old);
                        slot
                    })?;
                }
            }
            (cmp_cx, desc, deform, k0_byval, k0_abbrev, direct, first, maxatt, all_byval_rest)
        };

        Ok((
            Box::new(Self {
                cmp_cx,
                desc,
                nkeys: nk,
                first,
                maxatt,
                attnos: attnos_in.to_vec(),
                ssup,
                deform,
                k0_byval,
                k0_abbrev,
                direct,
                all_byval_rest,
                byval,
                fast_key,
                cmp_ops: Cell::new(0),
            }),
            key,
        ))
    }

    pub(super) fn extract_slot(
        &self,
        cx: *mut HostMemCtx,
        slot_p: *mut HostSlot,
        out: &mut Vec<u8>,
    ) -> Result<(u64, u32), SiftError> {
        // SAFETY: `cx` and `slot_p` are live PG handles matching `self.desc`.
        unsafe {
            let slot = slot_p.cast::<pg::TupleTableSlot>();
            let (k0, flags, mt) = pg_try_call(|| {
                let mut k0 = 0u64;
                let mut flags = 0u32;
                if self.nkeys > 0 && (self.k0_byval || self.k0_abbrev) {
                    let mut isnull = false;
                    let d = pg::slot_getattr(slot, c_int::from(self.attnos[0]), &mut isnull);
                    if isnull {
                        flags = BSORT_K0_NULL_FLAG;
                    } else if self.k0_abbrev {
                        let ops = self.cmp_ops.get().wrapping_add(1);
                        self.cmp_ops.set(ops);
                        if ops % 64 == 0 {
                            pg::MemoryContextReset(self.cmp_cx);
                        }
                        let old = sift_pg_base::pg::mcxt_switch(self.cmp_cx.cast());
                        let ss0 = self.ssup.as_ptr().cast_mut();
                        if let Some(conv) = (*ss0).abbrev_converter {
                            k0 = conv(d, ss0) as u64;
                        }
                        sift_pg_base::pg::mcxt_switch(old);
                    } else {
                        k0 = d as u64;
                    }
                }
                let old = sift_pg_base::pg::mcxt_switch(cx);
                let mt = pg::ExecCopySlotMinimalTuple(slot);
                sift_pg_base::pg::mcxt_switch(old);
                (k0, flags, mt)
            })?;

            struct PfreeGuard(*mut c_void);
            impl Drop for PfreeGuard {
                fn drop(&mut self) {
                    if !self.0.is_null() {
                        // SAFETY: `mt` was allocated by `ExecCopySlotMinimalTuple`.
                        unsafe { pg::pfree(self.0) };
                    }
                }
            }
            let _free_mt = PfreeGuard(mt.cast());

            let tlen = (*mt).t_len as usize;
            out.clear();
            if self.maxatt == 0 {
                out.extend_from_slice(core::slice::from_raw_parts(mt.cast::<u8>(), tlen));
                return Ok((k0, flags));
            }
            let n = self.nkeys - self.first;
            let off = maxalign(tlen as u64) as usize;
            let total = off + n * (size_of::<pg::Datum>() + size_of::<bool>());
            out.reserve(total);
            out.extend_from_slice(core::slice::from_raw_parts(mt.cast::<u8>(), tlen));
            out.resize(total, 0);

            pg_try_call(|| {
                pg::ExecStoreMinimalTuple(mt, self.deform, false);
                pg::slot_getsomeattrs(self.deform, self.maxatt);
                let keys = out.as_mut_ptr().add(off).cast::<pg::Datum>();
                let nulls = keys.add(n).cast::<bool>();
                let mt_base = mt as usize;
                let vals = (*self.deform).tts_values;
                let isnulls = (*self.deform).tts_isnull;
                for i in 0..n {
                    let k = self.first + i;
                    let att = (self.attnos[k] - 1) as usize;
                    let is_n = *isnulls.add(att);
                    *nulls.add(i) = is_n;
                    let mut v = if is_n { 0 } else { *vals.add(att) };
                    if !is_n && !self.byval[k] {
                        v = v.wrapping_sub(mt_base);
                    }
                    *keys.add(i) = v;
                }
                if let Some(clear) = (*(*self.deform).tts_ops).clear {
                    clear(self.deform);
                }
            })?;
            Ok((k0, flags))
        }
    }

    /// # Safety
    /// Must be called inside `pg_try_call`; `a` and `b` must point to rows extracted by `extract_slot`.
    unsafe fn cmp_inner(&self, a: *const u8, ak0: u64, anull: bool, b: *const u8, bk0: u64, bnull: bool) -> c_int {
        if self.nkeys == 0 {
            return 0;
        }
        // SAFETY: `a` and `b` are live rows produced by `extract_slot` with `MinimalTupleData` prefix and key tail.
        unsafe {
            let ssup_base = self.ssup.as_ptr().cast_mut();
            let mut start = if self.direct && (anull || !self.k0_abbrev) { 1 } else { 0 };
            let mut c: c_int;
            if start == 0 && self.k0_byval && !self.k0_abbrev && !self.direct {
                let fk0 = self.fast_key[0] & 0x0F;
                if (2..=5).contains(&fk0) {
                    if anull || bnull {
                        c = pg::apply_sort_comparator(0, anull, 0, bnull, ssup_base);
                    } else {
                        c = bsort_cmp_byval_fast(fk0, ak0 as pg::Datum, bk0 as pg::Datum);
                        if (self.fast_key[0] & 0x80) != 0 {
                            c = -c;
                        }
                    }
                    if c != 0 {
                        return c;
                    }
                    start = 1;
                    if self.nkeys == 1 {
                        return 0;
                    }
                }
            }

            let alen = (*a.cast::<pg::MinimalTupleData>()).t_len as u64;
            let blen = (*b.cast::<pg::MinimalTupleData>()).t_len as u64;
            let ka = a.add(maxalign(alen) as usize).cast::<pg::Datum>();
            let kb = b.add(maxalign(blen) as usize).cast::<pg::Datum>();
            let tail_n = self.nkeys - self.first;
            let na_vec = ka.add(tail_n).cast::<bool>();
            let nb_vec = kb.add(tail_n).cast::<bool>();

            if start == 1 || (self.direct && self.k0_abbrev) || (!self.k0_byval && !self.k0_abbrev) {
                let mut fall_to_slow = false;
                while start < self.nkeys {
                    let i = start - self.first;
                    let na = *na_vec.add(i);
                    let nb = *nb_vec.add(i);
                    if na || nb {
                        c = pg::apply_sort_comparator(0, na, 0, nb, ssup_base.add(start));
                    } else {
                        let x = *ka.add(i);
                        let y = *kb.add(i);
                        let fraw = self.fast_key[start];
                        let fk = fraw & 0x0F;
                        match fk {
                            1 | 6 => {
                                let (Some(sa), Some(sb)) =
                                    (bsort_inline_varlena(a.add(x)), bsort_inline_varlena(b.add(y)))
                                else {
                                    fall_to_slow = true;
                                    break;
                                };
                                if fk == 6 {
                                    if sa == sb {
                                        c = 0;
                                    } else {
                                        fall_to_slow = true;
                                        break;
                                    }
                                } else {
                                    c = sa.cmp(sb) as c_int;
                                }
                            }
                            7 => {
                                let (ax, ay) = (x as i32, y as i32);
                                c = c_int::from(ax > ay) - c_int::from(ax < ay);
                            }
                            8 => {
                                let (ax, ay) = (x as i64, y as i64);
                                c = c_int::from(ax > ay) - c_int::from(ax < ay);
                            }
                            9 => c = c_int::from(x > y) - c_int::from(x < y),
                            2..=5 => c = bsort_cmp_byval_fast(fk, x, y),
                            _ => {
                                fall_to_slow = true;
                                break;
                            }
                        }
                        if (fraw & 0x80) != 0 {
                            c = -c;
                        }
                    }
                    if c != 0 {
                        return c;
                    }
                    start += 1;
                }
                if !fall_to_slow {
                    return 0;
                }
            }

            if !self.direct && (self.k0_byval || self.k0_abbrev) {
                c = pg::apply_sort_comparator(ak0 as pg::Datum, anull, bk0 as pg::Datum, bnull, ssup_base);
                if c != 0 || (self.nkeys == 1 && (anull || !self.k0_abbrev)) {
                    return c;
                }
                start = usize::from(anull || !self.k0_abbrev);
            }

            let mut old = ptr::null_mut();
            if !self.all_byval_rest {
                let ops = self.cmp_ops.get().wrapping_add(1);
                self.cmp_ops.set(ops);
                if ops % 64 == 0 {
                    pg::MemoryContextReset(self.cmp_cx);
                }
                old = sift_pg_base::pg::mcxt_switch(self.cmp_cx.cast());
            }

            let mut res = 0;
            for k in start..self.nkeys {
                let i = k - self.first;
                let na = *na_vec.add(i);
                let nb = *nb_vec.add(i);
                let mut da = *ka.add(i);
                let mut db = *kb.add(i);
                if !self.byval[k] {
                    da = a.add(da) as pg::Datum;
                    db = b.add(db) as pg::Datum;
                }
                res = if k == 0 && self.k0_abbrev {
                    apply_sort_abbrev_full_comparator(da, na, db, nb, ssup_base)
                } else {
                    pg::apply_sort_comparator(da, na, db, nb, ssup_base.add(k))
                };
                if res != 0 {
                    break;
                }
            }
            if !old.is_null() {
                sift_pg_base::pg::mcxt_switch(old);
            }
            res
        }
    }

    pub(super) fn cmp_tuple(
        &self,
        a: *const u8,
        ak0: u64,
        anull: bool,
        b: *const u8,
        bk0: u64,
        bnull: bool,
    ) -> Result<c_int, SiftError> {
        // SAFETY: `a` and `b` are valid extracted tuple rows in the sort arena/run.
        unsafe { pg_try_call(|| self.cmp_inner(a, ak0, anull, b, bk0, bnull)) }
    }

    pub(super) fn sort_entries(
        &self,
        arena: &[u8],
        entries: &mut [BsEntry],
        key: &BsFirstKey,
        depth: i32,
        run_comparisons: &mut u64,
    ) -> Result<(), SiftError> {
        let mut cmp_count = *run_comparisons;
        let arena_ptr = arena.as_ptr();
        // SAFETY: `entries` offsets point into `arena`; `fallible_introsort_stoppable` does no heap allocations.
        let res = unsafe {
            pg_try_call(|| {
                let mut cmp = |a: &BsEntry, b: &BsEntry| -> Result<c_int, SiftError> {
                    cmp_count += 1;
                    let anull = (a.len_flags & BSORT_K0_NULL_FLAG) != 0;
                    let bnull = (b.len_flags & BSORT_K0_NULL_FLAG) != 0;
                    if key.i32_key || key.i64_key || key.unsigned_key {
                        let c = if anull || bnull {
                            let af = c_int::from(anull ^ key.nulls_first);
                            let bf = c_int::from(bnull ^ key.nulls_first);
                            c_int::from(af > bf) - c_int::from(af < bf)
                        } else {
                            let mut c = if key.i32_key {
                                let (ax, ay) = (a.k0 as i32, b.k0 as i32);
                                c_int::from(ax > ay) - c_int::from(ax < ay)
                            } else if key.i64_key {
                                let (ax, ay) = (a.k0 as i64, b.k0 as i64);
                                c_int::from(ax > ay) - c_int::from(ax < ay)
                            } else {
                                c_int::from(a.k0 > b.k0) - c_int::from(a.k0 < b.k0)
                            };
                            if key.reverse {
                                c = -c;
                            }
                            c
                        };
                        if c != 0 {
                            return Ok(c);
                        }
                        if key.single && (anull || !key.abbreviated) {
                            return Ok(c_int::from(a.off > b.off) - c_int::from(a.off < b.off));
                        }
                    }
                    let c = self.cmp_inner(
                        arena_ptr.add(a.off as usize),
                        a.k0,
                        anull,
                        arena_ptr.add(b.off as usize),
                        b.k0,
                        bnull,
                    );
                    Ok(if c != 0 { c } else { c_int::from(a.off > b.off) - c_int::from(a.off < b.off) })
                };
                let mut check = || -> Result<bool, SiftError> {
                    if pg::InterruptPending != 0 {
                        pg::ProcessInterrupts();
                    }
                    Ok(false)
                };
                fallible_introsort_stoppable(entries, depth, &mut cmp, &mut check)
            })
        };
        *run_comparisons = cmp_count;
        res?
    }
}
