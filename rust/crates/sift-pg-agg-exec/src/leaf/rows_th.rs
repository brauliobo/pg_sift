use crate::abi::spec::CSiftAggSpec;

use crate::shared::exec_abi_vec::CSiftVec;
use crate::topn::rows::CSiftAggRows;
use crate::two::hash::{CTwoHash, HashRow};
use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::{HostMemCtx, HostSlot, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg::{MinimalTupleData, Node, PlanState};
pub fn sift_r3_rows_init_pg<'a>(
    cx: &'a HostMemCtx,
    r: &mut CSiftAggRows,
) -> Result<Option<PgRef<'a, sift_abi::PgTupleDesc>>, sift_host::SiftError> {
    let mut tuple_desc = core::ptr::null_mut();
    let mut sort_state = core::ptr::null_mut();
    let mut input_slot = core::ptr::null_mut();
    let mut output_slot = core::ptr::null_mut();
    let mut temp_context = core::ptr::null_mut();
    let mut text_count = 0;
    let mut simd_first = 0;
    let mut descending = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_rows_init(
                cx.as_ptr().cast(),
                r.spec.cast(),
                r.base_typid.as_mut_ptr(),
                &mut tuple_desc,
                &mut sort_state,
                &mut input_slot,
                &mut output_slot,
                &mut temp_context,
                u64::from(r.bounded),
                u64::from(r.by_code),
                &mut text_count,
                &mut simd_first,
                &mut descending,
                eb,
            )
        })?;
        r.text_items = text_count as u32;
        r.simd_key0 = simd_first != 0;
        r.desc = descending != 0;
        r.sort = sort_state.cast();
        r.in_slot = input_slot.cast();
        r.out_slot = output_slot.cast();
        r.tmp = temp_context;
        Ok(PgRef::from_raw(tuple_desc))
    }
}
pub fn sift_r3_rows_sort_put(r: &CSiftAggRows) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = (*r.spec).keys.count() + 1;
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_rows_bsort_put(
                i64::from(n),
                r.sort.cast(),
                r.in_slot.cast(),
                r.values.as_ptr(),
                r.isnull.as_ptr(),
                eb,
            )
        })
    }
}
pub fn sift_r3_rows_sort_finish(r: &CSiftAggRows) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::host::sift_bsort_finish(r.sort.cast())) }
}
pub fn sift_r3_rows_sort_next(r: &mut CSiftAggRows) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let n = (*r.spec).keys.count() + 1;
        th_eval_flag(|flag, eb| {
            super::leaves::sift_pg_rows_bsort_get(
                i64::from(n),
                r.sort.cast(),
                r.out_slot.cast(),
                r.values.as_mut_ptr(),
                r.isnull.as_mut_ptr(),
                flag,
                eb,
            )
        })
    }
}
pub fn sift_r3_rows_sort_skip(r: &CSiftAggRows, n: i64) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::host::sift_bsort_skip(r.sort.cast(), n);
        })
    }
}
pub fn sift_r3_rows_sort_end(r: &mut CSiftAggRows) {
    unsafe {
        crate::host::sift_bsort_end(r.sort.cast());
        r.sort = ptr::null_mut();
        for slot in [r.in_slot, r.out_slot] {
            if !slot.is_null() {
                crate::abi::pg_sys::ExecDropSingleTupleTableSlot(slot.cast());
            }
        }
    }
}
pub fn sift_r3_rows_text_datum(text: &[u8], sbuf: &mut [u8; 127]) -> Result<u64, sift_host::SiftError> {
    let mut text_datum = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_rows_datum_text(
                text.as_ptr(),
                sbuf.as_mut_ptr().cast(),
                text.len() as u64,
                &mut text_datum,
                eb,
            )
        })?;
    }
    Ok(text_datum)
}
pub fn sift_r3_rows_key_datum(
    spec: &CSiftAggSpec,
    base_typid: u32,
    k: i32,
    v: &CSiftVec,
    row: u16,
    sbuf: &mut [u8; 127],
) -> Result<(u64, bool), sift_host::SiftError> {
    let mut datum = 0;
    let mut null_flag = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_rows_datum_key(
                i64::from(k),
                ptr::from_ref(spec).cast(),
                ptr::from_ref(v).cast(),
                sbuf.as_mut_ptr().cast(),
                u64::from(base_typid),
                u64::from(row),
                &mut datum,
                &mut null_flag,
                eb,
            )
        })?;
        Ok((datum, null_flag != 0))
    }
}
pub fn sift_r3_rows_int_key_datum(typid: u32, val: i64) -> u64 {
    unsafe { super::direct::sift_leaf_int_key(typid, val) }
}
pub fn sift_r3_rows_datum_f4_wide(d: u64) -> f64 {
    crate::host::sift_f4_datum_wide(d as usize)
}
pub(crate) use super::direct::sift_leaf_text as sift_r3_rows_text_worst_bytes;
unsafe extern "C" {
    pub fn sift_r3_rows_cand_compare_fn() -> unsafe extern "C" fn(*mut c_void, i32, u64, bool, *mut c_void) -> i32;
}
#[repr(C)]
struct R3TwoHashPg {
    cell_key: *mut *mut sift_pg_sys::pg::ExprState,
    spine_key: *mut *mut sift_pg_sys::pg::ExprState,
    eq: *mut sift_pg_sys::pg::FmgrInfo,
    spine_eq: *mut sift_pg_sys::pg::FmgrInfo,
    cell_hash: *mut sift_pg_sys::pg::FmgrInfo,
    spine_hash: *mut sift_pg_sys::pg::FmgrInfo,
    match_qual: *mut sift_pg_sys::pg::ExprState,
    econtext: *mut sift_pg_sys::pg::ExprContext,
}

macro_rules! th_try {
    ($body:expr) => {
        sift_pg_base::pg::guard(|| {
            // SAFETY: Caller passes live two-hash state and PostgreSQL executor pointers.
            unsafe { $body }
        })
        .map_err(sift_host::SiftError::from)
    };
}

macro_rules! th_plain {
    ($body:expr) => {{
        // SAFETY: Caller passes live two-hash state initialized in `sift_r3_th_init_pg`.
        unsafe { $body }
    }};
}

#[inline]
fn th_can_match(h: &CTwoHash, isnull: &[bool]) -> bool {
    let n = h.nkeys.max(0) as usize;
    let ns = th_plain!(sift_pg_base::guard::opt_slice(h.null_safe, n));
    !isnull.iter().zip(ns.iter()).any(|(&null, &safe)| null && !safe)
}

fn th_keys_hash(h: &CTwoHash, for_spine: bool) -> u64 {
    let mut hash = 0u64;
    let n = h.nkeys.max(0) as usize;
    th_plain!({
        let pg = &*h.pg_keys.cast::<R3TwoHashPg>();
        let (keys, fns, dst, isnull) = if for_spine {
            (pg.spine_key, pg.spine_hash, h.keys, h.key_nulls)
        } else {
            (pg.cell_key, pg.cell_hash, h.probe, h.probe_null)
        };
        for k in 0..n {
            let mut nu = false;
            let state = *keys.add(k);
            let d = match (*state).evalfunc {
                Some(f) => f(state, pg.econtext, &mut nu),
                None => {
                    nu = true;
                    0
                }
            };
            *isnull.add(k) = nu;
            *dst.add(k) = d as u64;
            let hv = if nu {
                0u64
            } else {
                u64::from(sift_pg_sys::pg::FunctionCall1Coll(fns.add(k), *h.coll.add(k), d) as u32)
            };
            hash = sift_abi::hash::fold64(hash, hv);
        }
    });
    sift_abi::hash::fmix64(hash)
}

fn th_prepare_probe(h: &mut CTwoHash, slot: &HostSlot) {
    th_plain!({
        sift_pg_sys::pg::MemoryContextReset(h.probe_cx.cast());
        let pg = &mut *h.pg_keys.cast::<R3TwoHashPg>();
        (*pg.econtext).ecxt_scantuple = slot.as_ptr().cast();
        h.probe_hash = th_keys_hash(h, false);
    });
}

fn th_keys_equal(h: &CTwoHash, left: Option<&HashRow>, right: &HashRow) -> Result<bool, sift_host::SiftError> {
    let lh = left.map_or(h.probe_hash, |l| l.hash);
    if lh != right.hash {
        return Ok(false);
    }
    th_try!({
        let p = &*h.pg_keys.cast::<R3TwoHashPg>();
        let n = h.nkeys.max(0) as usize;
        let (lk, ln, fns, check_oid) = match left {
            Some(l) => (l.key, l.isnull, p.spine_eq, true),
            None => (h.probe, h.probe_null, p.eq, false),
        };
        for k in 0..n {
            if *ln.add(k) || *right.isnull.add(k) {
                if !(*h.null_safe.add(k) && *ln.add(k) && *right.isnull.add(k)) {
                    return false;
                }
            } else if (!check_oid || (*fns.add(k)).fn_oid != 0)
                && sift_pg_sys::pg::FunctionCall2Coll(
                    fns.add(k),
                    *h.coll.add(k),
                    *lk.add(k) as usize,
                    *right.key.add(k) as usize,
                ) == 0
            {
                return false;
            }
        }
        true
    })
}

pub fn sift_r3_th_init_pg(
    dim: PgListRef<'_, Node>,
    ps: &mut PlanState,
    econtext: &sift_abi::PgExprContext,
    cx: &HostMemCtx,
    h: &mut CTwoHash,
) -> Result<(), sift_host::SiftError> {
    use core::mem::size_of;
    use sift_pg_sys::pg;
    th_try!({
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr().cast());
        let dl = dim.as_ptr().cast::<pg::List>();
        let d0 = (*(*dl).elements.add(0)).ptr_value.cast::<pg::Integer>();
        let ck = (*(*dl).elements.add(1)).ptr_value.cast::<pg::List>();
        let sk = (*(*dl).elements.add(2)).ptr_value.cast::<pg::List>();
        let ol = (*(*dl).elements.add(3)).ptr_value.cast::<pg::List>();
        let ops = (*(*ol).elements.add(0)).ptr_value.cast::<pg::List>();
        let colls = (*(*ol).elements.add(1)).ptr_value.cast::<pg::List>();
        let ns = (*(*ol).elements.add(2)).ptr_value.cast::<pg::List>();
        let match_expr = (*(*ol).elements.add(3)).ptr_value.cast::<pg::List>();
        let nk = if ck.is_null() { 0 } else { (*ck).length };
        let nku = nk.max(0) as usize;

        let p = pg::palloc0(size_of::<R3TwoHashPg>()).cast::<R3TwoHashPg>();
        h.left = (*d0).ival == crate::two::abi::TWO_DIM_SPINE_LEFT;
        h.budget = crate::host::sift_hash_budget();
        h.rows_cx = crate::host::sift_mem_allocset_create(cx.as_ptr().cast(), c"sift spine rows".as_ptr());
        h.eval_cx = pg::AllocSetContextCreateInternal(
            cx.as_ptr().cast(),
            c"sift spine keys".as_ptr(),
            pg::ALLOCSET_SMALL_MINSIZE as usize,
            pg::ALLOCSET_SMALL_INITSIZE as usize,
            pg::ALLOCSET_SMALL_MAXSIZE as usize,
        )
        .cast();
        h.probe_cx = pg::AllocSetContextCreateInternal(
            cx.as_ptr().cast(),
            c"sift spine probe".as_ptr(),
            pg::ALLOCSET_SMALL_MINSIZE as usize,
            pg::ALLOCSET_SMALL_INITSIZE as usize,
            pg::ALLOCSET_SMALL_MAXSIZE as usize,
        )
        .cast();

        h.nkeys = nk;
        h.pg_keys = p.cast();
        (*p).econtext = econtext.as_ptr().cast();
        let alloc_n = |sz: usize| pg::palloc(nku.max(1) * sz);
        let alloc0_n = |sz: usize| pg::palloc0(nku.max(1) * sz);
        (*p).cell_key = alloc_n(size_of::<*mut pg::ExprState>()).cast();
        (*p).spine_key = alloc_n(size_of::<*mut pg::ExprState>()).cast();
        (*p).eq = alloc0_n(size_of::<pg::FmgrInfo>()).cast();
        (*p).spine_eq = alloc0_n(size_of::<pg::FmgrInfo>()).cast();
        (*p).cell_hash = alloc0_n(size_of::<pg::FmgrInfo>()).cast();
        (*p).spine_hash = alloc0_n(size_of::<pg::FmgrInfo>()).cast();

        h.coll = alloc_n(size_of::<pg::Oid>()).cast();
        h.null_safe = alloc_n(size_of::<bool>()).cast();
        h.key_len = alloc_n(size_of::<i16>()).cast();
        h.key_byval = alloc_n(size_of::<bool>()).cast();
        h.spine_typid = alloc_n(size_of::<pg::Oid>()).cast();
        h.cell_len = alloc_n(size_of::<i16>()).cast();
        h.cell_byval = alloc_n(size_of::<bool>()).cast();
        h.probe = alloc_n(size_of::<u64>()).cast();
        h.probe_null = alloc_n(size_of::<bool>()).cast();
        h.keys = alloc0_n(size_of::<u64>()).cast();
        h.key_nulls = alloc_n(size_of::<bool>()).cast();

        for k in 0..nku {
            let o = (*(*ops).elements.add(k)).oid_value;
            let ck_e = (*(*ck).elements.add(k)).ptr_value.cast::<pg::Expr>();
            let sk_e = (*(*sk).elements.add(k)).ptr_value.cast::<pg::Expr>();
            *(*p).cell_key.add(k) = pg::ExecInitExpr(ck_e, ptr::null_mut());
            *(*p).spine_key.add(k) = pg::ExecInitExpr(sk_e, ptr::null_mut());
            let styp = pg::exprType(sk_e.cast());
            *h.spine_typid.add(k) = styp;
            pg::get_typlenbyval(styp, h.key_len.add(k), h.key_byval.add(k));
            pg::get_typlenbyval(pg::exprType(ck_e.cast()), h.cell_len.add(k), h.cell_byval.add(k));
            pg::fmgr_info(pg::get_opcode(o), (*p).eq.add(k));
            let mut req = 0u32;
            if pg::get_compatible_hash_operators(o, ptr::null_mut(), &mut req) {
                pg::fmgr_info(pg::get_opcode(req), (*p).spine_eq.add(k));
            }
            let (mut l, mut r) = (0u32, 0u32);
            if !pg::get_op_hash_functions(o, &mut l, &mut r) {
                return Err(sift_host::SiftError::invariant(
                    "an equality of the spine of a two-level aggregate has no hash function",
                ));
            }
            pg::fmgr_info(l, (*p).cell_hash.add(k));
            pg::fmgr_info(r, (*p).spine_hash.add(k));
            *h.coll.add(k) = (*(*colls).elements.add(k)).oid_value;
            *h.null_safe.add(k) = (*(*ns).elements.add(k)).int_value != 0;
        }
        (*p).match_qual = pg::ExecInitQual(match_expr, ptr::null_mut());
        h.has_match = !(*p).match_qual.is_null();
        h.slot = pg::MakeSingleTupleTableSlot(ps.ps_ResultTupleDesc, &raw const pg::TTSOpsMinimalTuple).cast();
        Ok(())
    })?
}
pub fn sift_r3_th_exec_proc_node(ps: &mut PlanState) -> Result<Option<&HostSlot>, sift_host::SiftError> {
    use sift_pg_base::pg::executor::Slot;
    Ok(sift_pg_base::pg::guard(|| unsafe {
        if !ps.chgParam.is_null() {
            sift_pg_sys::pg::ExecReScan(ps);
        }
        (ps.ExecProcNode?)(ps).cast::<HostSlot>().as_ref().filter(|slot| !slot.is_empty())
    })?)
}
pub fn sift_r3_th_plan_rows(ps: Option<&PlanState>) -> f64 {
    unsafe { ps.and_then(|state| state.plan.as_ref()).map_or(0.0, |plan| plan.plan_rows) }
}
pub fn sift_r3_th_eval_spine_row(
    h: &mut CTwoHash,
    slot: &HostSlot,
) -> Result<Option<(u64, ptr::NonNull<MinimalTupleData>, u32, usize)>, sift_host::SiftError> {
    use core::mem::size_of;
    use sift_pg_sys::pg;
    th_try!({
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(h.eval_cx.cast());
        let p = &*h.pg_keys.cast::<R3TwoHashPg>();
        (*p.econtext).ecxt_outertuple = slot.as_ptr().cast();
        let row_hash = th_keys_hash(h, true);
        let n = h.nkeys.max(0) as usize;
        let keep = h.left || th_can_match(h, sift_pg_base::guard::opt_slice(h.key_nulls, n));
        if !keep {
            return Ok(None);
        }
        let mt = pg::ExecCopySlotMinimalTuple(slot.as_ptr().cast());
        let tlen = (*mt).t_len;
        let mut b =
            size_of::<HashRow>() + (tlen as usize) + n * (size_of::<u64>() + size_of::<bool>()) + 4 * size_of::<i64>();
        for k in 0..n {
            if !*h.key_nulls.add(k) && !*h.key_byval.add(k) {
                b = b.saturating_add(pg::datumGetSize(*h.keys.add(k) as usize, false, i32::from(*h.key_len.add(k))));
            }
        }
        let tuple = ptr::NonNull::new(mt).ok_or_else(|| sift_host::SiftError::invariant("missing hash tuple"))?;
        Ok(Some((row_hash, tuple, tlen, b)))
    })?
}
pub fn sift_r3_th_save_row_in_rows_cx(
    h: &mut CTwoHash,
    tmp_tup: ptr::NonNull<MinimalTupleData>,
    tlen: u32,
    dst_row: &mut MaybeUninit<HashRow>,
) -> Result<(), sift_host::SiftError> {
    use core::mem::size_of;
    use sift_pg_sys::pg;
    th_try!({
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(h.rows_cx.cast());
        let dst = dst_row.as_mut_ptr();
        let n = h.nkeys.max(0) as usize;
        let tup = pg::palloc(tlen as usize);
        sift_pg_base::guard::copy_opt(tmp_tup.as_ptr().cast::<u8>(), tup.cast::<u8>(), tlen as usize);
        (*dst).tuple = tup.cast();
        (*dst).key = pg::palloc(n.max(1) * size_of::<u64>()).cast();
        (*dst).isnull = pg::palloc(n.max(1) * size_of::<bool>()).cast();
        sift_pg_base::guard::copy_opt(h.key_nulls.cast::<u8>(), (*dst).isnull.cast::<u8>(), n * size_of::<bool>());
        for k in 0..n {
            *(*dst).key.add(k) = if *h.key_nulls.add(k) {
                0
            } else {
                pg::datumCopy(*h.keys.add(k) as usize, *h.key_byval.add(k), i32::from(*h.key_len.add(k))) as u64
            };
        }
    })
}
pub fn sift_r3_th_finish_eval(h: &mut CTwoHash) {
    th_plain!({
        sift_pg_sys::pg::MemoryContextReset(h.eval_cx.cast());
        let p = &*h.pg_keys.cast::<R3TwoHashPg>();
        sift_pg_sys::pg::MemoryContextReset((*p.econtext).ecxt_per_tuple_memory);
    });
}
pub(crate) fn spine_rows_equal(hash: &CTwoHash, left: &HashRow, right: &HashRow) -> Result<bool, sift_host::SiftError> {
    th_keys_equal(hash, Some(left), right)
}
pub fn sift_r3_th_row_equals_probe(h: &CTwoHash, r: &HashRow) -> Result<bool, sift_host::SiftError> {
    th_keys_equal(h, None, r)
}
fn th_eval_flag(f: impl FnOnce(&mut u64, &mut SiftErrBuf) -> SiftStatus) -> Result<bool, sift_host::SiftError> {
    let mut flag = 0u64;
    crate::guard::call_host(|eb| f(&mut flag, eb))?;
    Ok(flag != 0)
}
pub fn sift_r3_th_eval_match(h: &mut CTwoHash, row: &HashRow) -> Result<bool, sift_host::SiftError> {
    th_try!({
        let p = &*h.pg_keys.cast::<R3TwoHashPg>();
        (*p.econtext).ecxt_outertuple = sift_pg_sys::pg::ExecStoreMinimalTuple(row.tuple, h.slot.cast(), false);
        let ok = sift_pg_sys::pg::ExecQual(p.match_qual, p.econtext);
        sift_pg_sys::pg::MemoryContextReset((*p.econtext).ecxt_per_tuple_memory);
        ok
    })
}
pub fn sift_r3_th_store_slot<'a>(h: &'a CTwoHash, row: &HashRow) -> &'a HostSlot {
    unsafe { &*super::direct::sift_leaf_hash_slot(ptr::from_ref(h).cast_mut().cast(), row.tuple.cast()).cast() }
}
pub fn sift_r3_th_probe_eval(h: &mut CTwoHash, cell: &HostSlot) -> Result<bool, sift_host::SiftError> {
    th_try!({
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(h.probe_cx.cast());
        th_prepare_probe(h, cell);
        let n = h.nkeys.max(0) as usize;
        for k in 0..n {
            if !*h.probe_null.add(k) && !*h.cell_byval.add(k) {
                *h.probe.add(k) =
                    sift_pg_sys::pg::datumCopy(*h.probe.add(k) as usize, false, i32::from(*h.cell_len.add(k))) as u64;
            }
        }
        let ok = th_can_match(h, sift_pg_base::guard::opt_slice(h.probe_null, n));
        let p = &*h.pg_keys.cast::<R3TwoHashPg>();
        sift_pg_sys::pg::MemoryContextReset((*p.econtext).ecxt_per_tuple_memory);
        ok
    })
}
pub fn sift_r3_th_spill_row(h: &mut CTwoHash, r: &HashRow) -> Result<(), sift_host::SiftError> {
    use sift_pg_sys::pg;
    let sz = th_try!({
        let n = h.nkeys.max(0) as usize;
        let tlen = (*r.tuple).t_len as usize;
        let mut sz = tlen;
        for k in 0..n {
            sz = sz.saturating_add(pg::datumEstimateSpace(
                *r.key.add(k) as usize,
                *r.isnull.add(k),
                *h.key_byval.add(k),
                i32::from(*h.key_len.add(k)),
            ));
        }
        if sz > h.record_cap {
            h.record = if h.record.is_null() {
                pg::MemoryContextAllocExtended(h.cx.cast(), sz, sift_pg_base::abi::consts::MCXT_ALLOC_HUGE as i32)
                    .cast()
            } else {
                pg::repalloc_huge(h.record.cast(), sz).cast()
            };
            h.record_cap = sz;
        }
        sift_pg_base::guard::copy_opt(r.tuple.cast::<u8>(), h.record, tlen);
        let mut at = h.record.add(tlen).cast::<core::ffi::c_char>();
        for k in 0..n {
            pg::datumSerialize(
                *r.key.add(k) as usize,
                *r.isnull.add(k),
                *h.key_byval.add(k),
                i32::from(*h.key_len.add(k)),
                &mut at,
            );
        }
        Ok::<usize, sift_host::SiftError>(sz)
    })??;
    let rec = th_plain!(sift_pg_base::guard::opt_slice(h.record, sz));
    crate::two::hash::two_hash_spill(h, false, r.hash, rec)
}
pub fn sift_r3_th_put_cell_pg(h: &mut CTwoHash, cell: &HostSlot) -> Result<(), sift_host::SiftError> {
    use sift_pg_sys::pg;
    let fetched = th_try!({
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(h.probe_cx.cast());
        th_prepare_probe(h, cell);
        let n = h.nkeys.max(0) as usize;
        let out = if th_can_match(h, sift_pg_base::guard::opt_slice(h.probe_null, n)) {
            let slot = cell.as_ptr().cast::<pg::TupleTableSlot>();
            let (mt, sf) = match (*(*slot).tts_ops).get_minimal_tuple {
                Some(f) => (f(slot), false),
                None => (pg::ExecCopySlotMinimalTuple(slot), true),
            };
            Some((mt, (*mt).t_len as usize, sf))
        } else {
            None
        };
        let p = &*h.pg_keys.cast::<R3TwoHashPg>();
        pg::MemoryContextReset((*p.econtext).ecxt_per_tuple_memory);
        out
    })?;
    if let Some((mt, len, sf)) = fetched {
        let rec = th_plain!(sift_pg_base::guard::opt_slice(mt.cast::<u8>(), len));
        let res = crate::two::hash::two_hash_spill(h, true, h.probe_hash, rec);
        if sf {
            th_try!(pg::pfree(mt.cast()))?;
        }
        res?;
    }
    Ok(())
}
pub fn sift_r3_th_close_pg(h: &mut CTwoHash) {
    th_plain!({
        sift_pg_sys::pg::ExecDropSingleTupleTableSlot(h.slot.cast());
        let p = &*h.pg_keys.cast::<R3TwoHashPg>();
        sift_pg_sys::pg::MemoryContextReset((*p.econtext).ecxt_per_tuple_memory);
        sift_pg_sys::pg::MemoryContextDelete(h.rows_cx.cast());
        sift_pg_sys::pg::MemoryContextDelete(h.eval_cx.cast());
        sift_pg_sys::pg::MemoryContextDelete(h.probe_cx.cast());
    });
}
pub fn sift_r3_th_spill_level_part(hash: u64, level: u32, nparts: u32) -> u32 {
    let mixed = if level == 0 {
        hash
    } else {
        let mut k = hash.wrapping_add(u64::from(level).wrapping_mul(sift_abi::hash::SIFT_FIB64));
        k ^= k >> 33;
        k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
        k ^= k >> 33;
        k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
        k ^ (k >> 33)
    };
    ((mixed >> 32) as u32) & (nparts - 1)
}
pub fn sift_r3_th_restore_spilled_row(
    h: &mut CTwoHash,
    hash: u64,
    record: &[u8],
    dst_row: &mut MaybeUninit<HashRow>,
) -> Result<(), sift_host::SiftError> {
    use core::mem::{offset_of, size_of};
    use sift_pg_sys::pg;
    th_try!({
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(h.rows_cx.cast());
        let off = offset_of!(MinimalTupleData, t_len);
        let tlen = u32::from_ne_bytes([record[off], record[off + 1], record[off + 2], record[off + 3]]) as usize;
        let mut at = record.as_ptr().add(tlen).cast_mut().cast::<core::ffi::c_char>();
        let dst = dst_row.as_mut_ptr();
        let n = h.nkeys.max(0) as usize;
        let tup = pg::palloc(tlen);
        sift_pg_base::guard::copy_opt(record.as_ptr(), tup.cast::<u8>(), tlen);
        (*dst).tuple = tup.cast();
        (*dst).key = pg::palloc(n.max(1) * size_of::<u64>()).cast();
        (*dst).isnull = pg::palloc(n.max(1) * size_of::<bool>()).cast();
        (*dst).hash = hash;
        (*dst).matched = false;
        (*dst).next = -1;
        for k in 0..n {
            *(*dst).key.add(k) = pg::datumRestore(&mut at, (*dst).isnull.add(k)) as u64;
        }
    })
}
