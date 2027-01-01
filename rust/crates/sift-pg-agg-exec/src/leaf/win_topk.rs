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
use sift_pg_base::pg::executor::Slot;
use sift_pg_base::pg::guard;
use sift_pg_sys::pg;
pub unsafe fn sift_r3_tf_put_strview(input: &TwoIn, r: u16, d: usize) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::guard::call_host(|eb| super::leaves::sift_pg_tf_put_strview(input.data, u64::from(r), d as u64, eb))
    }
}
pub unsafe fn sift_r3_tf_datum_copy(d: usize, typbyval: bool, typlen: i16) -> Result<usize, SiftError> {
    let res = unsafe { crate::abi::pg_sys::datum_copy_try(d as u64, typbyval, typlen.into())? };
    Ok(res as usize)
}
pub unsafe fn sift_r3_tf_flush(f: &mut TwoFold) -> Result<(), sift_host::SiftError> {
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
            let _ = crate::abi::pg_leaves::c_try(|| crate::abi::pg_leaves::sift_plan_reset(f.econtext.cast()));
        })
    }
}
pub(crate) unsafe fn eval_fold_expr(
    econtext: &PgExprContext,
    scantuple: Option<&HostSlot>,
    outertuple: Option<&HostSlot>,
    expr: &mut pg::ExprState,
    reset_after: bool,
) -> Result<(usize, bool), sift_host::SiftError> {
    let ec = econtext.as_ptr().cast::<pg::ExprContext>();
    let state = ptr::from_mut(expr);
    let eval = sift_pg_base::guard::require_cb(unsafe { (*state).evalfunc }, "evalfunc")?;
    Ok(guard(|| unsafe {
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
pub unsafe fn sift_r3_tf_slot_getattr(slot: &HostSlot, attno: c_int) -> Result<(usize, bool), sift_host::SiftError> {
    let val = unsafe { &*slot.as_ptr() }.value((attno - 1) as usize)?;
    Ok(match val {
        Some(v) => (v as usize, false),
        None => (0, true),
    })
}
pub unsafe fn sift_r3_tf_set_outer_tuple(econtext: &PgExprContext, spine: Option<&HostSlot>) {
    unsafe {
        super::direct::sift_leaf_outer(
            econtext.as_ptr().cast(),
            spine.map_or(ptr::null_mut(), |slot| slot.as_ptr().cast()),
        )
    };
}
pub unsafe fn sift_r3_tf_merge_cells(args: &SiftRsTwoFoldMergeVecsArgs<'_>) -> Result<(), SiftError> {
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
pub unsafe fn sift_r3_tf_group_finish(f: &TwoFold) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            crate::host::sift_agg_group_finish(f.group.cast());
        })
    }
}
pub unsafe fn sift_r3_tf_run_raw(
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
pub unsafe fn sift_r3_ps_collate_is_c(collid: u32) -> bool {
    unsafe { crate::abi::inline::sift_collate_is_c(collid) }
}
pub unsafe fn sift_r3_ps_varstr_cmp(va: &[u8], vb: &[u8], collid: u32) -> Result<i32, sift_host::SiftError> {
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
pub unsafe fn sift_r3_ps_datum_cmp(column: &PsCol, collid: u32, va: u64, vb: u64) -> Result<i32, sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| crate::abi::pg_sys::FunctionCall2Coll(column.cmp_fn.cast(), collid, va, vb) as i32)
    }
}
pub(crate) unsafe fn datum_column(
    cx: &HostMemCtx,
    typid: u32,
) -> Result<(i16, bool, Option<ptr::NonNull<pg::FmgrInfo>>), sift_host::SiftError> {
    let mut length = 0;
    let mut compare = core::ptr::null_mut();
    let mut by_value = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_ps_init_datum_col(
                &mut length,
                cx.as_ptr().cast(),
                &mut compare,
                u64::from(typid),
                &mut by_value,
                eb,
            )
        })?
    };
    Ok((length as i16, by_value != 0, ptr::NonNull::new(compare)))
}
pub unsafe fn sift_r3_ps_src_next(
    s: &mut CSiftAggSource,
    out: &mut CSiftAggBatch,
) -> Result<bool, sift_host::SiftError> {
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
pub unsafe fn sift_r3_gtopk_work_budget() -> u64 {
    unsafe { crate::abi::inline::sift_work_budget() }
}
pub unsafe fn sift_r3_gtopk_init_pg(t: &mut CSiftGTopK) -> Result<(), SiftError> {
    let mut attributes = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_gtopk_init(
                i64::from(t.nitems),
                &mut attributes,
                t.cx,
                t.desc,
                t.items.as_ptr().cast(),
                &mut t.ssup,
                eb,
            )
        })?;
    }
    t.natts = attributes as i32;
    Ok(())
}
pub unsafe fn sift_r3_gtopk_cmp_item(
    t: &CSiftGTopK,
    i: i32,
    va: u64,
    a_null: bool,
    vb: u64,
    b_null: bool,
) -> Result<i32, SiftError> {
    let mut gtopk_cmp_index1 = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_gtopk_cmp(
                i64::from(i),
                &mut gtopk_cmp_index1,
                t.ssup,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                0,
                va,
                u64::from(a_null),
                vb,
                u64::from(b_null),
                eb,
            )
        })?
    };
    let cmp = gtopk_cmp_index1;
    Ok(cmp as i32)
}
pub(crate) unsafe fn gtopk_row(
    t: &CSiftGTopK,
    values: &[u64],
    isnull: &[bool],
    dst: Option<&mut TopRow>,
) -> Result<u64, SiftError> {
    let mut bytes = 0;
    let pack = u64::from(dst.is_some());
    let (v, n, buf) = dst.map_or((ptr::null_mut(), ptr::null_mut(), ptr::null_mut()), |r| (r.values, r.isnull, r.vbuf));
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_gtopk_row(t.desc, values.as_ptr(), isnull.as_ptr(), v, n, buf, pack, &mut bytes, eb)
        })?;
    }
    Ok(bytes)
}
pub unsafe fn sift_r3_gtopk_sort_begin(t: &mut CSiftGTopK) -> Result<(), SiftError> {
    let (mut sort, mut input, mut output) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_gtopk_sort_init(
                i64::from(t.nitems),
                t.cx,
                t.desc,
                t.items.as_ptr().cast(),
                &mut sort,
                &mut input,
                &mut output,
                u64::from(t.k),
                u64::from(t.ties),
                eb,
            )
        })?;
    }
    (t.sort, t.in_slot, t.out_slot) = (sort, input, output);
    Ok(())
}
pub unsafe fn sift_r3_gtopk_sort_put(t: &CSiftGTopK, values: &[u64], isnull: &[bool]) -> Result<(), SiftError> {
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_gtopk_sort_put(
                i64::from(t.natts),
                t.sort,
                t.in_slot,
                values.as_ptr(),
                isnull.as_ptr(),
                eb,
            )
        })
    }
}
pub unsafe fn sift_r3_gtopk_sort_next(t: &mut CSiftGTopK) -> Result<(&[u64], &[bool]), SiftError> {
    let (mut values, mut nulls) = (ptr::null_mut(), ptr::null_mut());
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_gtopk_sort_get(t.sort, t.out_slot, &mut values, &mut nulls, eb)
        })?;
        Ok((crate::guard::opt_slice(values, t.natts as usize), crate::guard::opt_slice(nulls, t.natts as usize)))
    }
}
pub unsafe fn sift_r3_gtopk_sort_end(t: &mut CSiftGTopK) {
    unsafe {
        crate::shared::externs::tuplesort_end(t.sort);
        crate::abi::pg_sys::ExecDropSingleTupleTableSlot(t.in_slot);
        if !t.out_slot.is_null() {
            crate::abi::pg_sys::ExecDropSingleTupleTableSlot(t.out_slot);
        }
        t.sort = ptr::null_mut();
    }
}
pub unsafe fn sift_r3_topk_run_init_pg(
    cx: &HostMemCtx,
    desc: &sift_abi::PgTupleDesc,
) -> Result<(i32, ptr::NonNull<HostMemCtx>), SiftError> {
    let natts = unsafe { sift_pg_base::sys::pg_tupdesc_natts(desc.as_ptr().cast()) };
    let tmp = guard(|| unsafe { crate::host::sift_mem_allocset_create(cx.as_ptr(), c"sift agg top k".as_ptr()) })?;
    Ok((natts, ptr::NonNull::new(tmp).ok_or_else(|| SiftError::invariant("missing top-k context"))?))
}
pub unsafe fn sift_r3_topk_tmp_release(tmp: &HostMemCtx, uses: &mut u32) {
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
pub(crate) unsafe fn sift_r3_topk_having(h: &Having<'_>, values: &[u64], isnull: &[bool]) -> Result<bool, SiftError> {
    let mut ok = 0;
    unsafe {
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_topk_having(
                values.len() as i64,
                h.qual.as_ptr(),
                h.ec.as_ptr(),
                h.slot.as_ptr(),
                values.as_ptr(),
                isnull.as_ptr(),
                &mut ok,
                eb,
            )
        })?;
    }
    Ok(ok != 0)
}
pub unsafe fn sift_r3_topk_cand_keys(
    g: &CSiftAggGroup,
    set: &CAggSet,
    slot: Option<&CSiftAggSlot64>,
    cslot: Option<usize>,
    values: &mut [u64],
    isnull: &mut [bool],
    want: u32,
) -> Result<(), SiftError> {
    unsafe {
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
}
