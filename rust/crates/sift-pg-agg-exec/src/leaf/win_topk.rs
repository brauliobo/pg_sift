use crate::abi::vec::CSiftAggSlot64;
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::group::cells::{sift_rs_cells_dist_update, sift_rs_cells_update};
use crate::group::topk::{CSiftGTopK, TopRow};
use crate::leaf::grp_compact::group_compact_key_datums_rs;
use crate::leaf::grp_rec_out::group_key_datums_rs;
use crate::topn::topk_run::Having;

use crate::two::fold::{SiftRsTwoFoldMergeVecsArgs, TwoFold, TwoIn};
use crate::win::partsort::{CSiftAggBatch, CSiftAggSource, PsCol};
use core::ffi::c_int;
use core::ptr;
use sift_abi::{HostMemCtx, HostSlot, PgExprContext};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::executor::Slot;
use sift_pg_base::pg::guard;
use sift_pg_sys::pg;
unsafe extern "C-unwind" {
    fn sift_agg_result_put(typid: pg::Oid, data: *mut u8, r: u16, d: pg::Datum);
}
pub fn sift_r3_tf_put_strview(input: &TwoIn, r: u16, d: usize) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let cp = pg::datumCopy(d, false, -1);
            sift_agg_result_put(pg::TEXTOID, input.data, r, cp);
        })
    }
}
pub fn sift_r3_tf_datum_copy(d: usize, typbyval: bool, typlen: i16) -> Result<usize, SiftError> {
    let res = crate::abi::pg_sys::datum_copy_try(d as u64, typbyval, typlen.into())?;
    Ok(res as usize)
}
pub fn sift_r3_tf_flush(f: &mut TwoFold) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            let bs = &mut *f.bs.cast::<crate::abi::vec::CSiftBatchSel>();
            let n = f.n;
            bs.mask = [0u64; sift_vec::VEC_WORDS];
            let full = (n / 64) as usize;
            for w in 0..full {
                bs.mask[w] = u64::MAX;
            }
            if (n % 64) != 0 {
                bs.mask[full] = (1u64 << (n % 64)) - 1;
            }
            bs.n_raw = n;
            bs.n_active = n;
            bs.all_active = true;
            bs.has_sel = false;
            crate::host::sift_agg_group_update(f.group.cast(), bs, f.keyvec.cast(), f.argvec.cast());
            crate::pg::externs::MemoryContextReset(f.bcx);
            crate::abi::pg_leaves::sift_plan_reset(f.econtext.cast());
        })
    }
}
pub(crate) fn eval_fold_expr(
    econtext: &PgExprContext,
    scantuple: Option<&HostSlot>,
    outertuple: Option<&HostSlot>,
    expr: &mut pg::ExprState,
    reset_after: bool,
) -> Result<(usize, bool), sift_host::SiftError> {
    let ec = econtext.as_ptr().cast::<pg::ExprContext>();
    let state = ptr::from_mut(expr);
    unsafe {
        let eval = sift_pg_base::guard::require_cb((*state).evalfunc, "evalfunc")?;
        Ok(guard(|| {
            if let Some(scan) = scantuple {
                (*ec).ecxt_scantuple = scan.as_ptr().cast();
            }
            if outertuple.is_some() || scantuple.is_some() {
                (*ec).ecxt_outertuple = outertuple.map_or(ptr::null_mut(), |slot| slot.as_ptr().cast());
            }
            let mut nl = false;
            let datum = eval(state, ec, &mut nl);
            if reset_after {
                crate::pg::externs::MemoryContextReset((*ec).ecxt_per_tuple_memory.cast());
            }
            (datum as usize, nl)
        })?)
    }
}
pub fn sift_r3_tf_slot_getattr(slot: &HostSlot, attno: c_int) -> Result<(usize, bool), sift_host::SiftError> {
    let val = slot.value((attno - 1) as usize)?;
    Ok(match val {
        Some(v) => (v as usize, false),
        None => (0, true),
    })
}
pub fn sift_r3_tf_set_outer_tuple(econtext: &PgExprContext, spine: Option<&HostSlot>) {
    unsafe {
        super::direct::sift_leaf_outer(
            econtext.as_ptr().cast(),
            spine.map_or(ptr::null_mut(), |slot| slot.as_ptr().cast()),
        )
    };
}
pub fn sift_r3_tf_merge_cells(args: &SiftRsTwoFoldMergeVecsArgs<'_>) -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe {
        let group = &mut *args.f.group.cast();
        if args.distinct >= 0 {
            sift_rs_cells_dist_update(
                group,
                &args.distinct,
                1,
                ptr::null(),
                args.n,
                true,
                args.keyvec.cast(),
                ptr::null(),
                args.dist_arg.cast(),
                0,
                err,
            )
        } else {
            sift_rs_cells_update(
                group,
                ptr::null(),
                args.n,
                true,
                args.keyvec.cast(),
                ptr::null(),
                args.acc.cast(),
                0,
                ptr::null(),
                err,
            )
        }
    })
}
pub fn sift_r3_tf_group_finish(f: &TwoFold) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            crate::host::sift_agg_group_finish(f.group.cast());
        })
    }
}
pub fn sift_r3_tf_run_raw(
    ist: &mut crate::abi::state::CSiftAggStateTail,
    src: &crate::abi::win_topn::CSiftAggScanSrc,
    group: &mut CSiftAggGroup,
    keys: &mut [pg::ScanKeyData],
    snap: &sift_abi::HostSnap,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let unnest_run = sift_pg_base::guard::require_cb((*(*src.ops).jsonb).unnest_run, "unnest_run")?;
        super::direct::try_pg(|| {
            let cx = crate::host::sift_mem_allocset_create(
                crate::pg::externs::CurrentMemoryContext,
                c"sift agg two raw pass".as_ptr(),
            );
            let saved = crate::pg::externs::CurrentMemoryContext;
            crate::pg::externs::CurrentMemoryContext = cx.cast();
            if let Some(star) = sift_pg_base::pg::borrow::PgRef::from_raw(ist.star.cast()) {
                crate::host::sift_agg_star_open_raw(star);
            }
            loop {
                unnest_run(
                    src.spec.cast(),
                    ptr::from_mut(group).cast(),
                    src.heap,
                    src.index,
                    keys.as_mut_ptr().cast(),
                    keys.len() as i32,
                    snap.as_ptr(),
                    src.router,
                    (&raw mut ist.stats).cast(),
                    ist.star.cast(),
                );
                crate::pg::externs::MemoryContextReset(cx.cast());
                if !sift_pg_base::pg::borrow::PgRef::from_raw(ist.star.cast())
                    .is_some_and(crate::host::sift_agg_star_next_raw)
                {
                    break;
                }
            }
            crate::pg::externs::CurrentMemoryContext = saved;
            sift_pg_base::abi::externs::MemoryContextDelete(cx.cast());
        })
    }
}
pub fn sift_r3_ps_collate_is_c(collid: u32) -> bool {
    crate::abi::inline::sift_collate_is_c(collid)
}
pub fn sift_r3_ps_varstr_cmp(va: &[u8], vb: &[u8], collid: u32) -> Result<i32, sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            crate::abi::pg_sys::varstr_cmp(
                va.as_ptr().cast(),
                va.len() as i32,
                vb.as_ptr().cast(),
                vb.len() as i32,
                collid,
            )
        })
    }
}
pub fn sift_r3_ps_datum_cmp(column: &PsCol, collid: u32, va: u64, vb: u64) -> Result<i32, sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| crate::abi::pg_sys::FunctionCall2Coll(column.cmp_fn.cast(), collid, va, vb) as i32)
    }
}
pub(crate) fn datum_column(
    cx: &HostMemCtx,
    typid: u32,
) -> Result<(i16, bool, Option<ptr::NonNull<pg::FmgrInfo>>), sift_host::SiftError> {
    use core::mem::size_of;
    super::direct::try_pg(|| unsafe {
        let te = &*pg::lookup_type_cache(pg::getBaseType(typid), pg::TYPECACHE_CMP_PROC_FINFO as i32);
        let fn_ptr = if te.cmp_proc != 0 {
            let p = pg::MemoryContextAllocZero(cx.as_ptr().cast(), size_of::<pg::FmgrInfo>()).cast::<pg::FmgrInfo>();
            pg::fmgr_info_copy(p, ptr::from_ref(&te.cmp_proc_finfo).cast_mut(), cx.as_ptr().cast());
            p
        } else {
            ptr::null_mut()
        };
        (te.typlen, te.typbyval, ptr::NonNull::new(fn_ptr))
    })
}
pub fn sift_r3_ps_src_next(s: &mut CSiftAggSource, out: &mut CSiftAggBatch) -> Result<bool, sift_host::SiftError> {
    let next = sift_pg_base::guard::require_cb(s.next, "next")?;
    super::direct::try_pg(|| unsafe { next(s, out) })
}
unsafe extern "C" {
    pub fn sift_r3_ps_vtable(
        next_out: *mut Option<unsafe extern "C" fn(*mut CSiftAggSource, *mut CSiftAggBatch) -> bool>,
        fetch_out: *mut Option<
            unsafe extern "C" fn(*mut CSiftAggSource, u64, *const i16, i32, *mut u64, *mut bool) -> bool,
        >,
        close_out: *mut Option<unsafe extern "C" fn(*mut CSiftAggSource)>,
    );
}
pub fn sift_r3_gtopk_work_budget() -> u64 {
    crate::abi::inline::sift_work_budget()
}
pub fn sift_r3_gtopk_init_pg(t: &mut CSiftGTopK) -> Result<(), SiftError> {
    use core::mem::size_of;
    let (natts, ss) = super::direct::try_pg(|| unsafe {
        let n = t.nitems.max(0) as usize;
        let ss = pg::MemoryContextAllocZero(t.cx.cast(), n.max(1) * size_of::<pg::SortSupportData>())
            .cast::<pg::SortSupportData>();
        for (i, slot) in opt_slice_mut(ss, n).iter_mut().enumerate() {
            slot.ssup_cxt = t.cx.cast();
            slot.ssup_collation = t.items[i].collid;
            slot.ssup_nulls_first = t.items[i].nulls_first;
            slot.ssup_attno = (t.items[i].pos + 1) as i16;
            pg::PrepareSortSupportFromOrderingOp(t.items[i].sortop, slot);
        }
        ((*t.desc.cast::<pg::TupleDescData>()).natts, ss)
    })?;
    t.natts = natts;
    t.ssup = ss;
    Ok(())
}
pub fn sift_r3_gtopk_cmp_item(
    t: &CSiftGTopK,
    i: i32,
    va: u64,
    a_null: bool,
    vb: u64,
    b_null: bool,
) -> Result<i32, SiftError> {
    super::direct::try_pg(|| unsafe {
        let ssup = opt_slice_mut(t.ssup, t.nitems.max(0) as usize);
        pg::apply_sort_comparator(va as usize, a_null, vb as usize, b_null, &raw mut ssup[i as usize])
    })
}
pub(crate) fn gtopk_row(
    t: &CSiftGTopK,
    values: &[u64],
    isnull: &[bool],
    dst: Option<&mut TopRow>,
) -> Result<u64, SiftError> {
    const MAX_ALLOC_SIZE: u64 = 0x3fff_ffff;
    let maxalign = |x: usize| (x + 7) & !7;
    super::direct::try_pg(|| unsafe {
        let d = t.desc.cast::<pg::TupleDescData>();
        let natts = (*d).natts.max(0) as usize;
        if let Some(r) = dst {
            let mut at = 0usize;
            let (r_vals, r_nulls) = (opt_slice_mut(r.values, natts), opt_slice_mut(r.isnull, natts));
            let vbuf = opt_slice_mut(r.vbuf, r.vcap as usize);
            for c in 0..natts {
                let att = &*pg::TupleDescAttr(d, c);
                r_nulls[c] = isnull[c];
                if isnull[c] || att.attbyval {
                    r_vals[c] = if isnull[c] { 0 } else { values[c] };
                } else {
                    let sz = pg::datumGetSize(values[c] as usize, false, i32::from(att.attlen));
                    vbuf[at..at + sz].copy_from_slice(opt_slice(pg::DatumGetPointer::<u8>(values[c] as usize), sz));
                    r_vals[c] = vbuf[at..].as_ptr().addr() as u64;
                    at += maxalign(sz);
                }
            }
            Ok(0u64)
        } else {
            let mut tot = 0u64;
            for c in 0..natts {
                let att = &*pg::TupleDescAttr(d, c);
                if !isnull[c] && !att.attbyval {
                    tot += maxalign(pg::datumGetSize(values[c] as usize, false, i32::from(att.attlen))) as u64;
                }
            }
            if tot > MAX_ALLOC_SIZE {
                return Err(SiftError::limit(
                    "a row of an ORDER BY .. LIMIT of the groups is over 1 GB",
                    "Select fewer or narrower columns.",
                ));
            }
            Ok(tot)
        }
    })?
}
pub fn sift_r3_gtopk_sort_begin(t: &mut CSiftGTopK) -> Result<(), SiftError> {
    let (sort, input, output) = super::direct::try_pg(|| unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(t.cx.cast());
        let n = t.nitems.max(0) as usize;
        let mut att = [0i16; 16];
        let mut sop = [0u32; 16];
        let mut coll = [0u32; 16];
        let mut nf = [false; 16];
        for i in 0..n {
            att[i] = (t.items[i].pos + 1) as i16;
            sop[i] = t.items[i].sortop;
            coll[i] = t.items[i].collid;
            nf[i] = t.items[i].nulls_first;
        }
        let bounded = !t.ties && (t.k as i64) <= i64::from(i32::MAX);
        let opts = if bounded { pg::TUPLESORT_ALLOWBOUNDED } else { pg::TUPLESORT_NONE } as i32;
        let s = pg::tuplesort_begin_heap(
            t.desc.cast(),
            t.nitems,
            att.as_mut_ptr(),
            sop.as_mut_ptr(),
            coll.as_mut_ptr(),
            nf.as_mut_ptr(),
            pg::work_mem,
            ptr::null_mut(),
            opts,
        );
        if bounded {
            pg::tuplesort_set_bound(s, i64::from(t.k));
        }
        (
            s,
            pg::MakeSingleTupleTableSlot(t.desc.cast(), &raw const pg::TTSOpsVirtual).cast(),
            pg::MakeSingleTupleTableSlot(t.desc.cast(), &raw const pg::TTSOpsMinimalTuple).cast(),
        )
    })?;
    (t.sort, t.in_slot, t.out_slot) = (sort, input, output);
    Ok(())
}
unsafe fn fill_virtual_slot(sl: *mut pg::TupleTableSlot, values: &[u64], isnull: &[bool], n: usize) {
    use core::mem::size_of;
    // SAFETY: `sl` is a live virtual `TupleTableSlot` with capacity >= `n`.
    unsafe {
        if let Some(clear) = (*(*sl).tts_ops).clear {
            clear(sl);
        }
        if n > 0 {
            sift_pg_base::guard::copy_opt(
                values.as_ptr().cast::<u8>(),
                (*sl).tts_values.cast::<u8>(),
                n * size_of::<usize>(),
            );
            sift_pg_base::guard::copy_opt(
                isnull.as_ptr().cast::<u8>(),
                (*sl).tts_isnull.cast::<u8>(),
                n * size_of::<bool>(),
            );
        }
        (*sl).tts_flags &= !(pg::TTS_FLAG_EMPTY as u16);
        (*sl).tts_nvalid = (*(*sl).tts_tupleDescriptor).natts as i16;
    }
}

pub fn sift_r3_gtopk_sort_put(t: &CSiftGTopK, values: &[u64], isnull: &[bool]) -> Result<(), SiftError> {
    super::direct::try_pg(|| unsafe {
        let sl = t.in_slot.cast::<pg::TupleTableSlot>();
        fill_virtual_slot(sl, values, isnull, t.natts.max(0) as usize);
        pg::tuplesort_puttupleslot(t.sort, sl);
    })
}
pub fn sift_r3_gtopk_sort_next(t: &mut CSiftGTopK) -> Result<(&[u64], &[bool]), SiftError> {
    let (values, nulls) = super::direct::try_pg(|| unsafe {
        let sl = t.out_slot.cast::<pg::TupleTableSlot>();
        pg::tuplesort_gettupleslot(t.sort, true, false, sl, ptr::null_mut());
        pg::slot_getsomeattrs(sl, (*(*sl).tts_tupleDescriptor).natts);
        ((*sl).tts_values.cast::<u64>(), (*sl).tts_isnull.cast::<bool>())
    })?;
    Ok(unsafe { (crate::guard::opt_slice(values, t.natts as usize), crate::guard::opt_slice(nulls, t.natts as usize)) })
}
pub fn sift_r3_gtopk_sort_end(t: &mut CSiftGTopK) {
    unsafe {
        crate::shared::externs::tuplesort_end(t.sort);
        crate::abi::pg_sys::ExecDropSingleTupleTableSlot(t.in_slot);
        if !t.out_slot.is_null() {
            crate::abi::pg_sys::ExecDropSingleTupleTableSlot(t.out_slot);
        }
        t.sort = ptr::null_mut();
    }
}
pub fn sift_r3_topk_run_init_pg(
    cx: &HostMemCtx,
    desc: &sift_abi::PgTupleDesc,
) -> Result<(i32, ptr::NonNull<HostMemCtx>), SiftError> {
    unsafe {
        let natts = sift_pg_base::sys::pg_tupdesc_natts(desc.as_ptr().cast());
        let tmp = guard(|| crate::host::sift_mem_allocset_create(cx.as_ptr(), c"sift agg top k".as_ptr()))?;
        Ok((natts, ptr::NonNull::new(tmp).ok_or_else(|| SiftError::invariant("missing top-k context"))?))
    }
}
pub fn sift_r3_topk_tmp_release(tmp: &HostMemCtx, uses: &mut u32) {
    unsafe {
        let next = *uses + 1;
        if next >= 64 || crate::pg::externs::MemoryContextMemAllocated(tmp.as_ptr(), false) > 65536 {
            crate::pg::externs::MemoryContextReset(tmp.as_ptr());
            *uses = 0;
        } else {
            *uses = next;
        }
    }
}
pub(crate) fn sift_r3_topk_having(h: &Having<'_>, values: &[u64], isnull: &[bool]) -> Result<bool, SiftError> {
    super::direct::try_pg(|| unsafe {
        let sl = h.slot.as_ptr().cast::<pg::TupleTableSlot>();
        fill_virtual_slot(sl, values, isnull, values.len());
        let ec = h.ec.as_ptr().cast::<pg::ExprContext>();
        (*ec).ecxt_scantuple = sl;
        let ok = pg::ExecQual(h.qual.as_ptr(), ec);
        pg::MemoryContextReset((*ec).ecxt_per_tuple_memory);
        ok
    })
}
pub fn sift_r3_topk_cand_keys(
    g: &CSiftAggGroup,
    set: &CAggSet,
    slot: Option<&CSiftAggSlot64>,
    cslot: Option<usize>,
    values: &mut [u64],
    isnull: &mut [bool],
    want: u32,
) -> Result<(), SiftError> {
    if let Some(cslot) = cslot {
        group_compact_key_datums_rs(g, set, cslot, values, isnull, want)
    } else {
        group_key_datums_rs(
            g,
            set,
            slot.ok_or_else(|| SiftError::invariant("missing candidate slot"))?,
            values,
            isnull,
            want,
        )
    }
}
