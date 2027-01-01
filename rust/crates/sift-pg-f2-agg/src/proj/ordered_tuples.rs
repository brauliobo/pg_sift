use crate::common::{MemoryContextReset, pfree};
use crate::leaf::pg::CF2Batch;
use crate::leaf::pg_req::{
    cbs_main, expr, scan, sift_f2as_col_preds, sift_f2as_consume, sift_f2as_key_set, sift_f2as_sink,
    sift_f2as_sort_action, sift_f2as_sort_get, sift_f2as_tuple_form,
};
use crate::proj::ord::{CSiftF2KeyRange, f2_sort_alloc_state, f2_view_datum_err};
use crate::scan::batch::bridge::CSiftColRelPrefix;
use crate::scan::layout::{OrderedCursor, OrderedScan, ScanState};
use crate::scan::ord_cursor::COrdRow;
use crate::source::pred::CColView;
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLT_OTHER;
use sift_abi::handles::F2Scan;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_plan_cold::plan::quarantine::orch::sift_index_known_out;
use sift_pg_base::guard::run_ffi;
use sift_pg_base::pg::executor::Slot;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::server::tuplesort_puttupleslot;
use sift_pg_base::sys::pg_layout;
use sift_pg_f2_storage::storage::abi::base::CColDef;
use sift_pg_f2_storage::storage::abi::structs::{CSiftColSchema, CSiftPartDesc, CSiftPartSpec};
use sift_pg_sys::pg::IndexScanDescData;
use sift_pg_sys::pg::{HeapTupleData, ScanKeyData};
use sift_pg_table::col_am::preds_core::CColKeys;
unsafe fn f2_sort_put_slot_row(
    state: &ScanState,
    schema: &CSiftColSchema,
    views: *const CColView,
    r_idx: c_int,
    sort: *mut c_void,
    slot: &sift_abi::HostSlot,
    rowcx: *mut HostMemCtx,
    key0: u64,
    nkey: c_int,
    row: *const c_void,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let mut _old_mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(rowcx));
        let nret = state.nret.get().max(0) as usize;
        let mut cells = Vec::with_capacity(nret + 1 + nkey.max(0) as usize);
        cells.push((0, key0 as usize));
        for j in 0..nret {
            let rl = state.ret_leaf[j].get() as usize;
            let mut dv = 0usize;
            if let Some(column) = slot.column(j + 1)
                && f2_view_datum_err(
                    schema.cols_ptr().add(rl),
                    views.add(rl),
                    r_idx,
                    &mut dv,
                    column.by_value,
                    column.size,
                    err,
                )
            {
                cells.push((j + 1, dv));
            }
        }
        if let Some(header) = row.cast::<COrdRow>().as_ref() {
            let knull = header.knull;
            for k in 0..nkey.max(0) as usize {
                if (knull >> k) & 1 == 0 {
                    cells.push((nret + 1 + k, header.key[k] as usize));
                }
            }
        }
        let _ = run_ffi(err, || {
            let fill = |values: &[Cell<usize>], nulls: &[Cell<bool>]| {
                for &(at, value) in &cells {
                    values[at].set(value);
                    nulls[at].set(false);
                }
            };
            Ok(slot.pass(fill, || tuplesort_puttupleslot(sort.cast(), slot.as_ptr()))?)
        });
        drop(_old_mcxt.take());
        MemoryContextReset(rowcx);
    }
}
pub(crate) unsafe fn sift_f2as_pg_ord_sort_slot_put(
    ordered: &OrderedScan,
    cursor: &mut OrderedCursor,
    to_slab: bool,
    row: *const c_void,
    b: *const CF2Batch,
    r_idx: c_int,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let state = ScanState::of(ordered.s);
        if to_slab && cursor.slab_sort.is_null() {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ordered.pcx);
            if let Some((put, get, sort)) = f2_sort_alloc_state(state, Some(ordered), cursor.slab_fwd, 4, err) {
                cursor.slab_put = put;
                cursor.slab_get = get;
                cursor.slab_sort = sort;
            }
            drop(_old_mcxt);
            if crate::common::err_failed(err) {
                return;
            }
        }
        let (sort, slot): (*mut c_void, *mut sift_abi::HostSlot) = if to_slab {
            (cursor.slab_sort, cursor.slab_put.cast())
        } else {
            (state.sort.get(), state.put.get().cast())
        };
        let header = &*row.cast::<COrdRow>();
        f2_sort_put_slot_row(
            state,
            &*ordered.schema,
            (*b).views,
            r_idx,
            sort,
            &*slot,
            ordered.rowcx,
            (header.tid << 1) | u64::from(header.maybe),
            ordered.nkey,
            row,
            err,
        );
    }
}
pub(crate) unsafe fn sift_f2as_pg_ord_slab_seek(
    ordered: &OrderedScan,
    cursor: &mut OrderedCursor,
    want: i64,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let mut cur = cursor.slab_cursor;
        if cur == want && cursor.slab_slot_valid {
            return;
        }
        let state = ScanState::of(ordered.s);
        let slab_sort = cursor.slab_sort;
        let slab_get = cursor.slab_get;
        let step = |forward, eb: *mut SiftErrBuf| {
            let mut request =
                expr::F2AsSortGet { forward, sort: slab_sort.cast(), slot: slab_get.cast(), ..Default::default() };
            sift_f2as_sort_get(&mut request, eb) == SiftStatus::Ok
        };
        if cur == want {
            if want == 0 {
                let mut tr = expr::F2AsSortAction { action: 1, sort: slab_sort.cast() };
                if sift_f2as_sort_action(&mut tr, err) != SiftStatus::Ok {
                    return;
                }
                cur = -1;
            } else {
                if !step(false, err) {
                    return;
                }
                cur -= 1;
            }
        }
        for _ in cur..want {
            if !step(true, err) {
                return;
            }
        }
        for _ in want..cur {
            if !step(false, err) {
                return;
            }
        }
        cursor.slab_cursor = want;
        let slot = &*slab_get.cast::<sift_abi::HostSlot>();
        let o = &mut *cursor.rows.cast::<COrdRow>();
        let read = run_ffi(err, || {
            let t = slot.value(0)?.unwrap_or(0) as u64;
            o.tid = t >> 1;
            o.maybe = (t & 1) as u8;
            o.row_idx = 0;
            o.retnull = 0;
            o.knull = 0;
            for k in 0..ordered.nkey.max(0) as usize {
                let value = slot.value(state.nret.get() as usize + 1 + k)?;
                o.knull |= u8::from(value.is_none()) << k;
                o.key[k] = value.unwrap_or(0) as i64;
            }
            Ok(())
        });
        cursor.slab_slot_valid = read == SiftStatus::Ok;
    }
}
unsafe fn publish_tuple(scan: *mut sift_abi::HostF2Scan, slot: *mut *mut c_void, off: usize, tuple: *mut c_void) {
    unsafe {
        *slot = tuple;
        scan.byte_add(off).cast::<*mut c_void>().write(tuple);
    }
}
unsafe fn form_tuple(
    scan: *mut sift_abi::HostIndexScan,
    index_only: bool,
    desc_off: usize,
    vp: *const usize,
    np: *const bool,
    err: *mut SiftErrBuf,
) -> Option<*mut c_void> {
    unsafe {
        let desc = scan.byte_add(desc_off).cast::<*mut c_void>().read();
        let mut fr = expr::F2AsTupleForm {
            is_index: index_only,
            descriptor: desc.cast(),
            values: crate::common::host_arg(vp),
            nulls: np.cast_mut(),
            ..Default::default()
        };
        (sift_f2as_tuple_form(&mut fr, err) == SiftStatus::Ok).then(|| fr.tuple.cast())
    }
}
fn returned_values(
    state: &ScanState,
    slot: &sift_abi::HostSlot,
    values: &mut [usize; 32],
    nulls: &mut [bool; 32],
) -> Result<(), sift_host::SiftError> {
    for j in 0..state.nret.get().max(0) as usize {
        let (at, value) = ((state.ret_att[j].get() - 1) as usize, slot.value(j + 1)?);
        values[at] = value.unwrap_or(0);
        nulls[at] = value.is_none();
    }
    Ok(())
}
pub(crate) unsafe fn sift_f2as_pg_ord_form_tuple(
    scan: *mut sift_abi::HostIndexScan,
    ordered: &mut OrderedScan,
    slab_get: *mut c_void,
    vals_in: *const u64,
    nulls_in: *const bool,
    tid: u64,
    maybe: bool,
    from_slab: bool,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let index_scan = &*scan.cast::<IndexScanDescData>();
        let blk = (tid >> 16) as u32;
        let off = (tid & 0xffff) as u16;
        let layout = pg_layout();
        let tid_off = layout.iscan_heaptid;
        let recheck_off = layout.iscan_recheck;
        scan.byte_add(tid_off).cast::<[u16; 3]>().write([(blk >> 16) as u16, blk as u16, off]);
        scan.byte_add(recheck_off).cast::<bool>().write(maybe);
        if !index_scan.xs_want_itup {
            return;
        }
        let state = ScanState::of(ordered.s);
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(state.cx.get());
        let mut vals = [0usize; 32];
        let mut nulls = [true; 32];
        let (vp, np) = if from_slab {
            let slot = &*slab_get.cast::<sift_abi::HostSlot>();
            if run_ffi(err, || returned_values(state, slot, &mut vals, &mut nulls)) != SiftStatus::Ok {
                return;
            }
            (vals.as_ptr(), nulls.as_ptr())
        } else {
            (vals_in.cast::<usize>(), nulls_in)
        };
        if ordered.itup_ok {
            if !ordered.itup.is_null() {
                pfree(ordered.itup.cast());
            }
            if let Some(it) = form_tuple(scan, true, layout.iscan_itupdesc, vp, np, err) {
                publish_tuple(scan.cast(), &raw mut ordered.itup, layout.iscan_itup, it);
                sift_pg_base::guard::copy_opt(scan.cast::<u8>().add(tid_off), it.cast::<u8>(), 6);
            }
        } else {
            if !state.htup.get().is_null() {
                pfree(state.htup.get().cast());
            }
            if let Some(hit) = form_tuple(scan, false, layout.iscan_hitupdesc, vp, np, err) {
                publish_tuple(scan.cast(), state.htup.as_ptr(), layout.iscan_hitup, hit);
            }
            if !from_slab {
                MemoryContextReset(ordered.rowcx);
            }
        }
        drop(_old_mcxt);
    }
}
pub(crate) unsafe fn sift_f2as_pg_scan_sort_put_row(
    state: &ScanState,
    schema: *const sift_abi::handles::SiftColSchema,
    key: u64,
    views: *const c_void,
    r_idx: c_int,
    err: &mut SiftErrBuf,
) {
    unsafe {
        f2_sort_put_slot_row(
            state,
            &*schema.cast(),
            views.cast(),
            r_idx,
            state.sort.get(),
            &*state.put.get().cast::<sift_abi::HostSlot>(),
            state.rowcx.get(),
            key,
            0,
            ptr::null(),
            err,
        );
    }
}
/* ---- Call sink, col_keys, lead_range, amcanreturn, returned_tuple ---- */
unsafe fn call_sink<T>(
    s: *mut sift_abi::HostF2Scan,
    request: &mut T,
    sink: unsafe extern "C" fn(*mut T, *mut SiftErrBuf) -> SiftStatus,
) {
    unsafe {
        let caller_cx = ScanState::of(s).caller_cx.get();
        let _mcxt = (!caller_cx.is_null()).then(|| sift_pg_base::pg::PgMcxtGuard::switch(caller_cx));

        pg_global::call(|eb| sink(request, eb));
    }
}
pub unsafe fn sift_f2_call_sink(s: *mut sift_abi::HostF2Scan, b: *const CF2Batch) {
    unsafe {
        let state = ScanState::of(s);
        let mut r = expr::F2AsConsume {
            callback: crate::common::host_arg(state.sink.get()),
            context: state.sink_arg.get().cast(),
            row: crate::common::host_arg(b),
        };
        call_sink(s, &mut r, sift_f2as_consume);
    }
}
pub unsafe extern "C" fn sift_f2_call_part_sink(
    s: *mut sift_abi::HostF2Scan,
    d: *const CSiftPartDesc,
    clean: bool,
    tids_unneeded: *mut bool,
) -> bool {
    unsafe {
        let state = ScanState::of(s);
        let mut r = expr::F2AsSink {
            last: clean,
            callback: crate::common::host_arg(state.part_sink.get()),
            context: state.sink_arg.get().cast(),
            part: crate::common::host_arg(d),
            result: tids_unneeded.cast(),
            ..Default::default()
        };
        call_sink(s, &mut r, sift_f2as_sink);
        r.accepted
    }
}
pub unsafe fn sift_r3_pg_scan_col_keys(index: *mut HostRel, out: *mut CColKeys, err: &mut SiftErrBuf) {
    unsafe {
        let Some(r_rel) = private_relation(index, err) else {
            return;
        };
        let (status, rr_fields) = crate::leaf::pg_req::f2_rel_fields(index.cast(), false, err);
        if status != SiftStatus::Ok {
            return;
        }
        let prefix = &*r_rel.cast::<CSiftColRelPrefix>();
        let schema = &*prefix.schema.cast::<CSiftColSchema>();
        let cbs = cbs_main();
        let kl_fn: unsafe extern "C" fn(*const c_void, c_int, *const c_char, c_int) -> c_int =
            *(&raw const cbs[10]).cast();

        *out = CColKeys {
            defs: schema.cols_ptr().cast(),
            ndefs: schema.ncols_raw(),
            first: prefix.first,
            idesc: rr_fields.descriptor.cast(),
            bare_bytea: false,
            whole_jsonb: false,
            infix: true,
            key_leaf: Some(kl_fn),
            key_leaf_arg: index.cast(),
            recheck: false,
        };
    }
}
#[inline]
fn spec_int_keys_rs(sp: &CSiftPartSpec) -> c_int {
    unsafe {
        sift_pg_base::guard::opt_slice(sp.sort_cols, sp.nsort.max(0) as usize)
            .iter()
            .take_while(|&&col| (*sp.kinds.add(col as usize)) as u32 == sift_abi::agg::SIFT_CELL_INT)
            .count() as c_int
    }
}
pub unsafe extern "C" fn sift_f2_scan_lead_range(
    index: *mut HostRel,
    keys: *const ScanKeyData,
    nkeys: c_int,
) -> CSiftF2KeyRange {
    unsafe {
        let mut out: CSiftF2KeyRange = sift_pg_base::zero::FromZeros::new_zeroed();

        pg_global::call(|eb| {
            let mut fr_ptr1: *mut u8 = core::ptr::null_mut();
            if scan::sift_pg_f2scan_f2_rel(index.cast(), (&raw mut fr_ptr1).cast(), eb) != SiftStatus::Ok {
                return crate::common::err_status(eb);
            }
            let mut ck: CColKeys = sift_pg_base::zero::FromZeros::new_zeroed();
            sift_r3_pg_scan_col_keys(index, (&raw mut ck).cast(), eb);
            if crate::common::err_failed(eb) {
                return crate::common::err_status(eb);
            }
            let f_rel = &*fr_ptr1.cast::<sift_pg_table::types::CSiftF2Rel>();
            if spec_int_keys_rs(&f_rel.spec) > 0 {
                let kc0 = i32::from(f_rel.key_cols()[0]);
                let keys = keys.cast::<sift_pg_sys::pg::ScanKeyData>();
                for i in 0..nkeys.max(0) as usize {
                    let sk = keys.add(i);
                    let attno = (*sk).sk_attno;
                    if *ck.first.add(attno as usize) == kc0 {
                        let mut pred = [0u8; 5 * 32];
                        let mut kp = expr::F2AsColPreds {
                            count: 1,
                            spec: crate::common::host_arg(sk),
                            predicates: pred.as_mut_ptr().cast(),
                            keys: (&raw mut ck).cast(),
                            ..Default::default()
                        };
                        if sift_f2as_col_preds(&mut kp, eb) == SiftStatus::Ok && kp.valid {
                            let mut ks = [0u8; 1816];
                            let mut kr = expr::F2AsKeySet {
                                count: 1,
                                relation: index.cast(),
                                spec: fr_ptr1.cast(),
                                predicates: pred.as_mut_ptr().cast(),
                                keys: ks.as_mut_ptr().cast(),
                                ..Default::default()
                            };
                            if sift_f2as_key_set(&mut kr, eb) == SiftStatus::Ok && kr.valid {
                                sift_pg_base::guard::copy_opt(ks.as_ptr().add(1688), (&raw mut out).cast::<u8>(), 104);
                            }
                        }
                        break;
                    }
                }
            }
            crate::common::err_status(eb)
        });

        out
    }
}
pub(crate) unsafe fn f2_amcanreturn_err(index: *mut HostRel, attno: c_int, err: &mut SiftErrBuf) -> bool {
    unsafe {
        if sift_index_known_out(index) {
            return false;
        }
        let Some(r_rel) = private_relation(index, err) else {
            return false;
        };
        let first: *const c_int = (*r_rel.cast::<CSiftColRelPrefix>()).first;
        let col_rel = &*r_rel.cast::<sift_pg_col::am::index_options::CSiftColRel>();
        let d = &*col_rel.meta.cols.cast::<CColDef>().add(*first.add(attno as usize) as usize);
        if d.r#type == SIFT_COLT_OTHER {
            *col_rel.ret.add(attno as usize)
                && *col_rel.nleaves.add(attno as usize) == 1
                && !d.path.is_null()
                && *d.path == 0
        } else {
            let mut ar_flag0: bool = Default::default();
            scan::sift_pg_f2scan_col_amcanreturn(index.cast(), &raw mut ar_flag0, attno, err) == SiftStatus::Ok
                && ar_flag0
        }
    }
}
pub unsafe extern "C" fn sift_f2_amcanreturn(index: *mut HostRel, attno: c_int) -> bool {
    let mut r = false;
    unsafe {
        pg_global::call(|eb| {
            r = f2_amcanreturn_err(index, attno, eb);
            crate::common::err_status(eb)
        });
    }
    r
}
pub unsafe extern "C" fn sift_f2_returned_tuple(
    scan: *mut sift_abi::HostIndexScan,
    s: *mut F2Scan,
) -> *mut HeapTupleData {
    unsafe {
        let state = ScanState::of(s);
        let nret = state.nret.get();
        let htup = state.htup.get();
        if nret == 0 && !htup.is_null() {
            return htup.cast();
        }
        let mut res = ptr::null_mut();

        pg_global::call(|eb| {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(state.cx.get());
            let mut vals = [0usize; 32];
            let mut nulls = [true; 32];
            if nret > 0 {
                let slot = &*state.get.get().cast::<sift_abi::HostSlot>();
                let status = run_ffi(eb, || returned_values(state, slot, &mut vals, &mut nulls));
                if status != SiftStatus::Ok {
                    return status;
                }
            }
            if !htup.is_null() {
                pfree(htup.cast());
            }
            let mut fr = expr::F2AsTupleForm {
                is_index: false,
                descriptor: scan.byte_add(pg_layout().iscan_hitupdesc).cast::<*mut c_void>().read().cast(),
                values: vals.as_mut_ptr().cast(),
                nulls: nulls.as_mut_ptr().cast(),
                ..Default::default()
            };
            if sift_f2as_tuple_form(&mut fr, eb) == SiftStatus::Ok {
                state.htup.set(fr.tuple.cast());
                res = fr.tuple.cast();
            }
            drop(_old_mcxt);
            crate::common::err_status(eb)
        });

        res
    }
}
unsafe fn private_relation(index: *mut HostRel, err: *mut SiftErrBuf) -> Option<*mut c_void> {
    let mut result = core::ptr::null_mut();
    let status =
        unsafe { scan::sift_pg_f2scan_col_rel_private(index.cast(), &mut result, core::ptr::null_mut(), false, err) };
    (status == SiftStatus::Ok && !result.is_null()).then_some(result.cast())
}
