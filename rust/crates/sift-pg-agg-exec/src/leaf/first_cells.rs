use crate::abi::spec::CSiftAggCall;
use crate::abi::vec::CSiftBatchSel;
use crate::first::exec::CSiftAggFirstKeys;
use crate::first::exec::FirstPass;
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::host::{sift_rs_group_fold_row, sift_rs_group_merge_acc};
use crate::spill::group::SetIndex;
use core::ptr::NonNull;
use sift_abi::acc::Acc;
use sift_abi::handles::{FirstPgState, SiftBlockSort};
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx};

use crate::shared::exec_abi_vec::CSiftVec;

use crate::win::dict::sift_rs_win_dict_intern_prep;
use crate::win::frame::{CSiftWinDict, CSiftWinVarLoc};

use core::ptr;
use sift_abi::{HostMemCtx, HostSlot};
use sift_pg_base::pg::{SpillFile, SpillPos};

const FIRST_NULL_HASH: u32 = 0x2545_F491;
const SIFT_AGG_FIRST_MAX_COLS: usize = 32;
const INT8_LESS_OPERATOR: u32 = 412;

#[repr(C)]
struct FirstPgStateRepr {
    desc: sift_pg_sys::pg::TupleDesc,
    hashfn: [sift_pg_sys::pg::FmgrInfo; SIFT_AGG_FIRST_MAX_COLS],
    eqfn: [sift_pg_sys::pg::FmgrInfo; SIFT_AGG_FIRST_MAX_COLS],
    ss: [sift_pg_sys::pg::SortSupportData; SIFT_AGG_FIRST_MAX_COLS],
    held: *mut sift_pg_sys::pg::TupleTableSlot,
    spilled: *mut sift_pg_sys::pg::TupleTableSlot,
    sdesc: sift_pg_sys::pg::TupleDesc,
    sput: *mut sift_pg_sys::pg::TupleTableSlot,
    sget: *mut sift_pg_sys::pg::TupleTableSlot,
    row_cx: sift_pg_sys::pg::MemoryContext,
}

#[inline]
const fn murmurhash32(mut h: u32) -> u32 {
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^ (h >> 16)
}

#[inline]
const fn hash_combine(a: u32, b: u32) -> u32 {
    a ^ b.wrapping_add(0x9e37_79b9).wrapping_add(a << 6).wrapping_add(a >> 2)
}

macro_rules! first_try {
    ($body:expr) => {
        sift_pg_base::pg::guard(|| {
            // SAFETY: Caller passes live first-row state and PostgreSQL executor pointers.
            unsafe { $body }
        })
        .map_err(sift_host::SiftError::from)
    };
}

fn first_same_group(
    ps: &mut FirstPgStateRepr,
    k: &CSiftAggFirstKeys,
    a: &mut sift_pg_sys::pg::TupleTableSlot,
    b: &mut sift_pg_sys::pg::TupleTableSlot,
) -> bool {
    let n = k.nkey.max(0) as usize;
    // SAFETY: `ps`, `a`, and `b` are live inside `first_try!`.
    unsafe {
        for i in 0..n {
            let (mut an, mut bn) = (false, false);
            let x = sift_pg_sys::pg::slot_getattr(a, i32::from(k.key_att[i]), &mut an);
            let y = sift_pg_sys::pg::slot_getattr(b, i32::from(k.key_att[i]), &mut bn);
            if an != bn || (!an && sift_pg_sys::pg::FunctionCall2Coll(&mut ps.eqfn[i], k.key_coll[i], x, y) == 0) {
                return false;
            }
        }
    }
    true
}

pub fn sift_r3_first_init_pg(
    cx: &HostMemCtx,
    desc: &sift_abi::PgTupleDesc,
    keys: &CSiftAggFirstKeys,
) -> Result<NonNull<FirstPgState>, sift_host::SiftError> {
    use core::mem::size_of;
    use sift_pg_sys::pg;
    let ptr = first_try!({
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr().cast());
        let td = desc.as_ptr().cast::<pg::TupleDescData>();
        let ps = pg::palloc0(size_of::<FirstPgStateRepr>()).cast::<FirstPgStateRepr>();
        (*ps).desc = td;
        for i in 0..(keys.nkey.max(0) as usize) {
            let (mut l, mut r) = (0u32, 0u32);
            if !pg::get_op_hash_functions(keys.key_eqop[i], &mut l, &mut r) {
                return Err(sift_host::SiftError::invariant(
                    "the planner offers a DISTINCT ON of columns whose equality has a hash function",
                ));
            }
            pg::fmgr_info(l, &mut (*ps).hashfn[i]);
            pg::fmgr_info(pg::get_opcode(keys.key_eqop[i]), &mut (*ps).eqfn[i]);
        }
        for i in 0..(keys.nord.max(0) as usize) {
            (*ps).ss[i].ssup_cxt = cx.as_ptr().cast();
            (*ps).ss[i].ssup_collation = keys.ord_coll[i];
            (*ps).ss[i].ssup_nulls_first = keys.ord_nulls_first[i];
            (*ps).ss[i].ssup_attno = keys.ord_att[i];
            pg::PrepareSortSupportFromOrderingOp(keys.ord_sortop[i], &mut (*ps).ss[i]);
        }
        (*ps).held = pg::MakeSingleTupleTableSlot(td, &raw const pg::TTSOpsMinimalTuple);
        (*ps).spilled = pg::MakeSingleTupleTableSlot(td, &raw const pg::TTSOpsMinimalTuple);
        let natts = (*td).natts;
        let sdesc = pg::tuple_desc(natts + 1, |d| {
            for i in 1..=natts {
                pg::TupleDescCopyEntry(d, i as i16, td, i as i16);
            }
            pg::TupleDescInitEntry(d, (natts + 1) as i16, c"seq".as_ptr(), pg::INT8OID, -1, 0);
        });
        (*ps).sdesc = sdesc;
        (*ps).sput = pg::MakeSingleTupleTableSlot(sdesc, &raw const pg::TTSOpsVirtual);
        (*ps).sget = pg::MakeSingleTupleTableSlot(sdesc, &raw const pg::TTSOpsMinimalTuple);
        (*ps).row_cx = crate::host::sift_mem_allocset_create(cx.as_ptr(), c"sift agg first row".as_ptr()).cast();
        Ok(ps.cast::<FirstPgState>())
    })??;
    NonNull::new(ptr).ok_or_else(|| sift_host::SiftError::invariant("missing first-row state"))
}
pub fn sift_r3_first_free_pg(pg_state: &FirstPgState) {
    unsafe { super::direct::sift_leaf_first_free(pg_state.as_ptr().cast()) };
}
pub(crate) fn sift_r3_first_pass_new_pg(
    parent_cx: &HostMemCtx,
    pg_state: &FirstPgState,
    keys: &CSiftAggFirstKeys,
    budget: u64,
    pass: &mut FirstPass,
    make_sort: bool,
) -> Result<(), sift_host::SiftError> {
    let (context, sort_state) = first_try!({
        let ps = &*pg_state.as_ptr().cast::<FirstPgStateRepr>();
        let cx = crate::host::sift_mem_allocset_create(parent_cx.as_ptr(), c"sift agg first pass".as_ptr());
        let sort = if make_sort {
            let nkey = keys.nkey.max(0) as usize;
            let nord = keys.nord.max(0) as usize;
            let n = nkey + nord + 1;
            let mut att = [0i16; SIFT_AGG_FIRST_MAX_COLS * 2 + 1];
            let mut sop = [0u32; SIFT_AGG_FIRST_MAX_COLS * 2 + 1];
            let mut coll = [0u32; SIFT_AGG_FIRST_MAX_COLS * 2 + 1];
            let mut nf = [false; SIFT_AGG_FIRST_MAX_COLS * 2 + 1];
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
            for i in 0..nkey {
                att[i] = keys.key_att[i];
                sop[i] = keys.key_sortop[i];
                coll[i] = keys.key_coll[i];
                nf[i] = keys.key_nulls_first[i];
            }
            for i in 0..nord {
                att[nkey + i] = keys.ord_att[i];
                sop[nkey + i] = keys.ord_sortop[i];
                coll[nkey + i] = keys.ord_coll[i];
                nf[nkey + i] = keys.ord_nulls_first[i];
            }
            att[n - 1] = (*ps.sdesc).natts as i16;
            sop[n - 1] = INT8_LESS_OPERATOR;
            coll[n - 1] = 0;
            nf[n - 1] = false;
            crate::host::sift_bsort_begin_tuple(
                cx,
                ps.sdesc.cast(),
                n as i32,
                att.as_ptr(),
                sop.as_ptr(),
                coll.as_ptr(),
                nf.as_ptr(),
                budget,
                -1,
                false,
            )
            .cast::<SiftBlockSort>()
        } else {
            ptr::null_mut()
        };
        (cx, sort)
    })?;
    pass.cx = context;
    pass.sort = sort_state;
    Ok(())
}
pub(crate) fn sift_r3_first_pass_free_pg(pass: &mut FirstPass) {
    unsafe {
        if !pass.sort.is_null() {
            crate::host::sift_bsort_end(pass.sort.cast());
        }
        sift_pg_base::abi::externs::MemoryContextDelete(pass.cx);
    };
}
pub fn sift_r3_first_row_hash(
    pg_state: &FirstPgState,
    keys: &CSiftAggFirstKeys,
    slot: &HostSlot,
    level: i32,
) -> Result<u32, sift_host::SiftError> {
    first_try!({
        let ps = &mut *pg_state.as_ptr().cast::<FirstPgStateRepr>();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ps.row_cx.cast());
        let mut h = murmurhash32((level as u32).wrapping_add(1));
        for i in 0..(keys.nkey.max(0) as usize) {
            let mut isn = false;
            let d = sift_pg_sys::pg::slot_getattr(slot.as_ptr().cast(), i32::from(keys.key_att[i]), &mut isn);
            let hv = if isn {
                FIRST_NULL_HASH
            } else {
                sift_pg_sys::pg::FunctionCall1Coll(&mut ps.hashfn[i], keys.key_coll[i], d) as u32
            };
            h = hash_combine(h, hv);
        }
        murmurhash32(h)
    })
}
pub fn sift_r3_first_same_group_held(
    pg_state: &FirstPgState,
    keys: &CSiftAggFirstKeys,
    slot: &HostSlot,
    held_tup: &sift_pg_base::sys::pg::MinimalTupleData,
) -> Result<bool, sift_host::SiftError> {
    first_try!({
        let ps = &mut *pg_state.as_ptr().cast::<FirstPgStateRepr>();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ps.row_cx.cast());
        sift_pg_sys::pg::ExecStoreMinimalTuple(ptr::from_ref(held_tup).cast_mut(), ps.held, false);
        let held = ps.held;
        first_same_group(ps, keys, &mut *slot.as_ptr().cast(), &mut *held)
    })
}
pub fn sift_r3_first_sorts_before_held(
    pg_state: &FirstPgState,
    keys: &CSiftAggFirstKeys,
    slot: &HostSlot,
) -> Result<bool, sift_host::SiftError> {
    first_try!({
        let ps = &mut *pg_state.as_ptr().cast::<FirstPgStateRepr>();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ps.row_cx.cast());
        let mut bef = false;
        for i in 0..(keys.nord.max(0) as usize) {
            let (mut an, mut bn) = (false, false);
            let x = sift_pg_sys::pg::slot_getattr(slot.as_ptr().cast(), i32::from(keys.ord_att[i]), &mut an);
            let y = sift_pg_sys::pg::slot_getattr(ps.held, i32::from(keys.ord_att[i]), &mut bn);
            let c = sift_pg_sys::pg::apply_sort_comparator(x, an, y, bn, &mut ps.ss[i]);
            if c != 0 {
                bef = c < 0;
                break;
            }
        }
        bef
    })
}
pub fn sift_r3_first_copy_min_tup(
    cx: &HostMemCtx,
    slot: &HostSlot,
) -> Result<NonNull<sift_pg_base::sys::pg::MinimalTupleData>, sift_host::SiftError> {
    let res = unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr());
        crate::abi::pg_leaves::c_try(|| crate::abi::pg_leaves::sift_pwt_minimal(slot.as_ptr()))
    };
    NonNull::new(res?).ok_or_else(|| sift_host::SiftError::invariant("missing minimal tuple"))
}
pub fn sift_r3_first_over_budget(pass_cx: &HostMemCtx, slot: &HostSlot, cap: u32, budget: u64) -> bool {
    let base = unsafe { super::direct::sift_leaf_first_bytes(pass_cx.as_ptr().cast(), slot.as_ptr().cast()) };
    base + u64::from(cap.max(64)) * 16 > budget
}
pub(crate) fn sift_r3_first_spill_put(
    cx: &HostMemCtx,
    pass: &mut FirstPass,
    part: usize,
    slot: &HostSlot,
    kb: i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            crate::pg::externs::CurrentMemoryContext = cx.as_ptr();
            let part_io = &mut pass.part[part];
            if (*part_io).is_null() {
                *part_io = crate::shared::externs::tuplestore_begin_heap(false, false, kb);
            }
            crate::shared::externs::tuplestore_puttupleslot(*part_io, slot.as_ptr());
        })
    }
}
pub fn sift_r3_first_sort_offer(
    pg_state: &FirstPgState,
    sort: &SiftBlockSort,
    slot: &HostSlot,
    seq: i64,
) -> Result<(), sift_host::SiftError> {
    use core::mem::size_of;
    use sift_pg_sys::pg;
    first_try!({
        let ps = &*pg_state.as_ptr().cast::<FirstPgStateRepr>();
        let sl = slot.as_ptr().cast::<pg::TupleTableSlot>();
        let na = (*(*sl).tts_tupleDescriptor).natts.max(0) as usize;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ps.row_cx.cast());
        pg::slot_getsomeattrs(sl, na as i32);
        if let Some(clear) = (*(*ps.sput).tts_ops).clear {
            clear(ps.sput);
        }
        sift_pg_base::guard::copy_opt(
            (*sl).tts_values.cast::<u8>(),
            (*ps.sput).tts_values.cast::<u8>(),
            na * size_of::<usize>(),
        );
        sift_pg_base::guard::copy_opt(
            (*sl).tts_isnull.cast::<u8>(),
            (*ps.sput).tts_isnull.cast::<u8>(),
            na * size_of::<bool>(),
        );
        *(*ps.sput).tts_values.add(na) = seq as usize;
        *(*ps.sput).tts_isnull.add(na) = false;
        (*ps.sput).tts_flags &= !(pg::TTS_FLAG_EMPTY as u16);
        (*ps.sput).tts_nvalid = (*(*ps.sput).tts_tupleDescriptor).natts as i16;
        crate::host::sift_bsort_put_slot(sort.as_ptr().cast(), ps.sput.cast());
    })
}
pub(crate) fn sift_r3_first_sort_next(
    pg_state: &FirstPgState,
    keys: &CSiftAggFirstKeys,
    pass: &mut FirstPass,
    first_call: bool,
    slot: &HostSlot,
) -> Result<bool, sift_host::SiftError> {
    use sift_pg_sys::pg;
    first_try!({
        let ps = &mut *pg_state.as_ptr().cast::<FirstPgStateRepr>();
        let sl = slot.as_ptr().cast::<pg::TupleTableSlot>();
        if first_call {
            crate::host::sift_bsort_finish(pass.sort.cast());
        }
        while crate::host::sift_bsort_get_slot(pass.sort.cast(), true, ps.sget.cast()) {
            if (&raw const pg::InterruptPending).read_volatile() != 0 {
                pg::ProcessInterrupts();
            }
            let diff = {
                let _row = sift_pg_base::pg::PgMcxtGuard::switch(ps.row_cx.cast());
                pass.last.is_null() || {
                    pg::ExecStoreMinimalTuple(pass.last, ps.held, false);
                    let (sget, held) = (ps.sget, ps.held);
                    !first_same_group(ps, keys, &mut *sget, &mut *held)
                }
            };
            pg::MemoryContextReset(ps.row_cx);
            if diff {
                if let Some(clear) = (*(*ps.held).tts_ops).clear {
                    clear(ps.held);
                }
                if let Some(clear) = (*(*sl).tts_ops).clear {
                    clear(sl);
                }
                {
                    let _pass = sift_pg_base::pg::PgMcxtGuard::switch(pass.cx.cast());
                    if !pass.last.is_null() {
                        pg::pfree(pass.last.cast());
                    }
                    pg::slot_getsomeattrs(ps.sget, (*(*ps.sget).tts_tupleDescriptor).natts);
                    pass.last = pg::form_minimal_tuple(ps.desc, (*ps.sget).tts_values, (*ps.sget).tts_isnull);
                }
                pg::ExecStoreMinimalTuple(pass.last, sl, false);
                return true;
            }
        }
        false
    })
}
pub fn sift_r3_first_tstore_get(
    pg_state: &FirstPgState,
    tstore: NonNull<sift_pg_base::sys::pg::Tuplestorestate>,
) -> Result<Option<&HostSlot>, sift_host::SiftError> {
    let sp = first_try!({
        let ps = &*pg_state.as_ptr().cast::<FirstPgStateRepr>();
        if sift_pg_sys::pg::tuplestore_gettupleslot(tstore.as_ptr(), true, false, ps.spilled) {
            ps.spilled.cast::<HostSlot>()
        } else {
            ptr::null_mut()
        }
    })?;
    Ok(unsafe { sp.as_ref() })
}
pub fn sift_r3_first_tstore_end(tstore: NonNull<sift_pg_base::sys::pg::Tuplestorestate>) {
    unsafe { crate::shared::externs::tuplestore_end(tstore.as_ptr()) };
}
pub fn sift_r3_first_store_tup(tup: &sift_pg_base::sys::pg::MinimalTupleData, slot: &HostSlot) {
    unsafe { super::direct::sift_leaf_store(ptr::from_ref(tup).cast(), slot.as_ptr()) };
}
pub fn sift_r3_first_row_cx_reset(pg_state: &FirstPgState) {
    unsafe { super::direct::sift_leaf_reset_row(pg_state.as_ptr().cast()) };
}
pub fn group_row_takes(g: &CSiftAggGroup, a: &CSiftAggCall, r: u16) -> bool {
    if a.fclause == 0 || !g.filters_active {
        return true;
    }
    unsafe {
        let bits = crate::filter::pivot::sift_fmasks_bits(g.fmasks, a.fclause - 1);
        *bits.add(usize::from(r >> 6)) & (1 << (r & 63)) != 0
    }
}
pub fn sift_r3_agg_set_bytes(set: &CAggSet) -> u64 {
    unsafe { super::direct::sift_leaf_bytes(ptr::from_ref(set).cast()) }
}
pub fn sift_r3_group_set_needs_check(
    g: &CSiftAggGroup,
    set: &CAggSet,
    ht_bytes: u64,
    was_near: bool,
    row_cap: u16,
) -> bool {
    unsafe {
        super::direct::sift_leaf_needs_check(
            core::ptr::from_ref(g).cast(),
            ptr::from_ref(set).cast(),
            ht_bytes,
            was_near,
            row_cap,
        )
    }
}
pub(crate) fn sift_r3_cells_table_only_pg(g: &mut CSiftAggGroup, set: SetIndex) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::leaf::grp_compact::native_group_compact_flush(g, set, false)?;
        let set = g.set_ptr(set.ordinal() as usize);
        if (*set).tlht.is_null() && (*set).ht.count() == 0 && !g.spilled {
            return crate::leaf::direct::try_pg(|| {
                crate::host::group_presize_set(g, &mut *set);
            });
        }
        Ok(())
    }
}
pub fn sift_r3_cells_enter_pg<'a>(
    g: &mut CSiftAggGroup,
    bs: &CSiftBatchSel,
    keys: &'a [Option<&'a CSiftVec>],
    args: &[Option<&CSiftVec>],
    filter_mask: u64,
) -> Result<&'a [Option<&'a CSiftVec>], sift_host::SiftError> {
    let mut vectors = keys.as_ptr();
    let mut address = ptr::from_mut(&mut vectors).cast();
    let mut old = ptr::null_mut();
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_cells_enter(
                ptr::from_mut(g).cast(),
                ptr::from_ref(bs).cast(),
                &mut address,
                args.as_ptr().cast(),
                &mut old,
                filter_mask,
                u64::from(filter_mask != 0 && !args.is_empty()),
                eb,
            )
        })?;
        Ok(crate::guard::opt_slice(vectors, keys.len()))
    }
}
pub fn sift_r3_cells_grouped_slots(
    g: &mut CSiftAggGroup,
    set: &mut CAggSet,
    chunk: u16,
    keys: &[Option<&CSiftVec>],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            crate::host::group_grouped_slots(g, set, chunk, keys.as_ptr().cast());
        })
    }
}
pub fn sift_r3_cells_leave_pg(
    g: &mut CSiftAggGroup,
    mcxt: sift_pg_base::pg::PgMcxtGuard,
) -> Result<(), sift_host::SiftError> {
    let result = crate::spill::group_ops::sift_rs_group_spill_if_over(g);
    drop(mcxt);
    result
}
pub fn sift_r3_cells_merge_acc(
    g: &mut CSiftAggGroup,
    a: &CSiftAggCall,
    dst: &mut Acc,
    src: &Acc,
) -> Result<(), sift_host::SiftError> {
    sift_rs_group_merge_acc(g, a, dst, src)
}
pub fn sift_r3_cells_fold_row(
    g: &mut CSiftAggGroup,
    a: &CSiftAggCall,
    acc: &mut Acc,
    v: &CSiftVec,
    r: u16,
) -> Result<(), sift_host::SiftError> {
    sift_rs_group_fold_row(g, a, acc, Some(v), None, r)
}
pub fn sift_r3_win_f8_add_slow(is_avg: bool, is_f4: bool, va: f64, vb: f64) -> Result<f64, sift_host::SiftError> {
    let op = 2 * usize::from(is_avg) + usize::from(is_f4);
    crate::host::nan_rule(op)
        .add(va, vb)
        .ok_or_else(|| crate::abi::inline::fold_error(sift_abi::acc::FoldErr::FloatOverflow))
}
pub(crate) fn create_allocset<'a>(
    parent: McxtRef<'a>,
    name: &'static core::ffi::CStr,
) -> Result<PgMemCtx<'a>, sift_host::SiftError> {
    unsafe {
        let cx = sift_pg_base::pg::guard(|| crate::host::sift_mem_allocset_create(parent.as_ptr(), name.as_ptr()))?;
        PgMemCtx::from_owned(cx).ok_or_else(|| sift_host::SiftError::invariant("missing window context"))
    }
}
pub fn sift_r3_get_typlenbyval(typid: u32) -> Result<(i16, bool), sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            let (mut tl, mut bv) = (0i16, false);
            sift_pg_sys::pg::get_typlenbyval(typid, &raw mut tl, &raw mut bv);
            (tl, bv)
        })
    }
}
pub fn sift_r3_win_dict_intern(
    d: &mut CSiftWinDict,
    cx: McxtRef<'_>,
    bytes: &[u8],
) -> Result<(u64, u32), sift_host::SiftError> {
    unsafe {
        let (code, inc, found) = sift_rs_win_dict_intern_prep(d, cx, bytes)?;
        if !found {
            let txt = sift_r3_cstring_to_text_in(cx, bytes)?;
            *(*d).vals.add(code as usize) = core::ptr::with_exposed_provenance_mut(txt as usize);
        }
        Ok((inc, code))
    }
}
pub fn sift_r3_win_var_write(
    var_spill: &mut Option<SpillFile>,
    var_off: &mut i64,
    is_str: bool,
    typbyval: bool,
    typlen: i16,
    d: u64,
    seek: bool,
) -> Result<CSiftWinVarLoc, sift_host::SiftError> {
    let file = match var_spill {
        Some(file) => file,
        none => none.insert(SpillFile::for_query()?),
    };
    let len = unsafe {
        let (buf, len) = super::direct::try_pg(|| {
            if is_str {
                let p: *mut u8 = core::ptr::with_exposed_provenance_mut(d as usize);
                (p, crate::abi::pg_sys::datumGetSize(d, false, -1))
            } else {
                let (tl, bv) = (i32::from(typlen), typbyval);
                let est = crate::abi::pg_sys::datumEstimateSpace(d, false, bv, tl);
                let b = crate::abi::pg_sys::MemoryContextAlloc(crate::pg::externs::CurrentMemoryContext, est);
                let mut at = b.cast::<core::ffi::c_char>();
                crate::abi::pg_sys::datumSerialize(d, false, bv, tl, &raw mut at);
                (b, at.cast::<u8>().offset_from_unsigned(b))
            }
        })?;
        if seek {
            file.seek(SpillPos::after(*var_off as u64))?;
        }
        file.write(crate::guard::opt_slice(buf, len))?;
        if !is_str {
            super::direct::try_pg(|| crate::pg::externs::pfree(buf))?;
        }
        len
    };
    let off = *var_off;
    *var_off += len as i64;
    Ok(CSiftWinVarLoc { off, len: len as u32 })
}
pub fn sift_r3_win_var_read(
    var_spill: Option<&SpillFile>,
    loc: &CSiftWinVarLoc,
    is_str: bool,
    tmp_cx: McxtRef<'_>,
) -> Result<u64, sift_host::SiftError> {
    let file = var_spill.ok_or_else(|| sift_host::SiftError::invariant("spilled frame values have no file"))?;
    unsafe {
        let buf = crate::common::pg_alloc_bytes(tmp_cx.as_ptr(), loc.len as usize, 0, true)?;
        file.seek(SpillPos::after(loc.off as u64))?;
        file.read(crate::guard::opt_slice_mut(buf, loc.len as usize))?;
        if is_str {
            return Ok(buf as usize as u64);
        }
        tmp_cx.switch(|| {
            crate::abi::pg_leaves::c_try(|| {
                let mut p = buf.cast::<core::ffi::c_char>();
                let mut is_null = false;
                let value = crate::abi::pg_sys::datumRestore(&raw mut p, &raw mut is_null);
                crate::pg::externs::pfree(buf);
                value
            })
        })
    }
}
pub fn sift_r3_cstring_to_text_in(cx: McxtRef<'_>, bytes: &[u8]) -> Result<u64, sift_host::SiftError> {
    cx.switch(|| unsafe {
        crate::abi::pg_leaves::c_try(|| {
            crate::abi::pg_sys::cstring_to_text_with_len(bytes.as_ptr().cast(), bytes.len() as core::ffi::c_int)
                as usize as u64
        })
    })
}
pub fn sift_r3_datum_copy_in(
    cx: McxtRef<'_>,
    d: u64,
    typbyval: bool,
    typlen: i16,
) -> Result<u64, sift_host::SiftError> {
    cx.switch(|| crate::abi::pg_sys::datum_copy_try(d, typbyval, typlen.into()))
}
pub fn sift_r3_datum_size(d: u64, typbyval: bool, typlen: i16) -> Result<usize, sift_host::SiftError> {
    unsafe { super::direct::try_pg(|| crate::abi::pg_sys::datumGetSize(d, typbyval, typlen as core::ffi::c_int)) }
}
