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
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_agg_plan_cold::plan::quarantine::orch::sift_index_known_out;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::executor::Slot;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::server::tuplesort_puttupleslot;
use sift_pg_base::sys::pg_layout;
use sift_pg_f2_storage::storage::abi::base::CColDef;
use sift_pg_f2_storage::storage::abi::structs::{CSiftColSchema, CSiftPartDesc, CSiftPartSpec};
use sift_pg_sys::pg::IndexScanDescData;
use sift_pg_sys::pg::{HeapTupleData, ScanKeyData};
use sift_pg_table::col_am::preds_core::CColKeys;
fn f2_sort_put_slot_row(
    state: &ScanState,
    schema: &CSiftColSchema,
    views: &[CColView],
    r_idx: c_int,
    sort: &mut c_void,
    slot: &sift_abi::HostSlot,
    rowcx: Option<&HostMemCtx>,
    key0: u64,
    nkey: c_int,
    row: Option<&COrdRow>,
) -> Result<(), SiftError> {
    let sort = ptr::from_mut(sort);
    unsafe {
        let result = (|| -> Result<(), SiftError> {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sift_pg_base::pg::mem::context_ptr(rowcx));
            let nret = state.nret.get().max(0) as usize;
            let mut cells = Vec::with_capacity(nret + 1 + nkey.max(0) as usize);
            cells.push((0, key0 as usize));
            let cols = schema.cols();
            for j in 0..nret {
                let rl = state.ret_leaf[j].get() as usize;
                let mut dv = 0usize;
                if let Some(column) = slot.column(j + 1)
                    && f2_view_datum_err(
                        ptr::from_ref(&cols[rl]),
                        ptr::from_ref(&views[rl]),
                        r_idx,
                        &mut dv,
                        column.by_value,
                        column.size,
                    )?
                {
                    cells.push((j + 1, dv));
                }
            }
            if let Some(header) = row {
                let knull = header.knull;
                for k in 0..nkey.max(0) as usize {
                    if (knull >> k) & 1 == 0 {
                        cells.push((nret + 1 + k, header.key[k] as usize));
                    }
                }
            }

            let fill = |values: &[Cell<usize>], nulls: &[Cell<bool>]| {
                for &(at, value) in &cells {
                    values[at].set(value);
                    nulls[at].set(false);
                }
            };
            Ok(slot.pass(fill, || tuplesort_puttupleslot(sort.cast(), slot.as_ptr()))?)
        })();
        MemoryContextReset(sift_pg_base::pg::mem::context_ptr(rowcx));
        result
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) sift_f2as_pg_ord_sort_slot_put(ordered: &OrderedScan, cursor: &mut OrderedCursor, to_slab: bool, header: &COrdRow, b: &CF2Batch, r_idx: c_int,) -> Result<(), SiftError> => {
    {
        let state = ScanState::of(&*ordered.s.cast());
        if to_slab && cursor.slab_sort.is_null() {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ordered.pcx);
            (cursor.slab_put, cursor.slab_get, cursor.slab_sort) =
                f2_sort_alloc_state(state, Some(ordered), cursor.slab_fwd, 4)?;
        }
        let (sort, slot): (*mut c_void, *mut sift_abi::HostSlot) = if to_slab {
            (cursor.slab_sort, cursor.slab_put.cast())
        } else {
            (state.sort.get(), state.put.get().cast())
        };
        let schema = &*ordered.schema;
        let views = sift_pg_base::guard::opt_slice(b.views, schema.ncols().max(0) as usize);
        f2_sort_put_slot_row(
            state,
            schema,
            views,
            r_idx,
            &mut *sort,
            &*slot,
            ordered.rowcx.as_ref(),
            (header.tid << 1) | u64::from(header.maybe),
            ordered.nkey,
            Some(header),
        )
    }
    };
}
pub(crate) fn sift_f2as_pg_ord_slab_seek(
    ordered: &OrderedScan,
    cursor: &mut OrderedCursor,
    want: i64,
) -> Result<(), SiftError> {
    unsafe {
        let mut cur = cursor.slab_cursor;
        if cur == want && cursor.slab_slot_valid {
            return Ok(());
        }
        let state = ScanState::of(&*ordered.s.cast());
        let slab_sort = cursor.slab_sort;
        let slab_get = cursor.slab_get;
        let step = |forward| {
            let mut request =
                expr::F2AsSortGet { forward, sort: slab_sort.cast(), slot: slab_get.cast(), ..Default::default() };
            pg_try(|eb| sift_f2as_sort_get(&mut request, eb))
        };
        if cur == want {
            if want == 0 {
                let mut tr = expr::F2AsSortAction { action: 1, sort: slab_sort.cast() };
                pg_try(|eb| sift_f2as_sort_action(&mut tr, eb))?;
                cur = -1;
            } else {
                step(false)?;
                cur -= 1;
            }
        }
        for _ in cur..want {
            step(true)?;
        }
        for _ in want..cur {
            step(false)?;
        }
        cursor.slab_cursor = want;
        let slot = &*slab_get.cast::<sift_abi::HostSlot>();
        let o = &mut *cursor.rows.cast::<COrdRow>();
        cursor.slab_slot_valid = false;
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
        cursor.slab_slot_valid = true;
        Ok(())
    }
}
crate::scan::pg_safe_fns! {
    form_tuple(scan: &sift_abi::HostIndexScan, index_only: bool, desc_off: usize, vp: &[usize], np: &[bool],) -> Result<*mut c_void, SiftError> => {
    {
        let desc = scan.as_ptr().byte_add(desc_off).cast::<*mut c_void>().read();
        let mut fr = expr::F2AsTupleForm {
            is_index: index_only,
            descriptor: desc.cast(),
            values: crate::common::host_arg(vp.as_ptr()),
            nulls: np.as_ptr().cast_mut(),
            ..Default::default()
        };
        pg_try(|eb| sift_f2as_tuple_form(&mut fr, eb))?;
        Ok(fr.tuple.cast())
    }
    };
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
pub(crate) fn sift_f2as_pg_ord_form_tuple(
    scan: &sift_abi::HostIndexScan,
    ordered: &mut OrderedScan,
    slab_get: Option<&sift_abi::HostSlot>,
    vals_in: &[u64],
    nulls_in: &[bool],
    tid: u64,
    maybe: bool,
    from_slab: bool,
) -> Result<(), SiftError> {
    unsafe {
        let index_scan = &*scan.as_ptr().cast::<IndexScanDescData>();
        let blk = (tid >> 16) as u32;
        let off = (tid & 0xffff) as u16;
        let layout = pg_layout();
        let tid_off = layout.iscan_heaptid;
        let recheck_off = layout.iscan_recheck;
        scan.as_ptr().byte_add(tid_off).cast::<[u16; 3]>().write([(blk >> 16) as u16, blk as u16, off]);
        scan.as_ptr().byte_add(recheck_off).cast::<bool>().write(maybe);
        if !index_scan.xs_want_itup {
            return Ok(());
        }
        let state = ScanState::of(&*ordered.s.cast());
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(state.cx.get());
        let mut vals = [0usize; 32];
        let mut nulls = [true; 32];
        let (vp, np) = if from_slab {
            let slot = slab_get.ok_or_else(|| SiftError::invariant("missing slab slot"))?;
            returned_values(state, slot, &mut vals, &mut nulls)?;
            (&vals[..], &nulls[..])
        } else {
            let n = vals_in.len().min(vals.len());
            for (dst, &v) in vals[..n].iter_mut().zip(&vals_in[..n]) {
                *dst = v as usize;
            }
            (&vals[..n], &nulls_in[..n.min(nulls_in.len())])
        };
        if ordered.itup_ok {
            if !ordered.itup.is_null() {
                pfree(ordered.itup.cast());
            }
            {
                let it = form_tuple(scan, true, layout.iscan_itupdesc, vp, np)?;
                ordered.itup = it;
                scan.as_ptr().byte_add(layout.iscan_itup).cast::<*mut c_void>().write(it);
                sift_pg_base::guard::copy_opt(scan.as_ptr().cast::<u8>().add(tid_off), it.cast::<u8>(), 6);
            }
        } else {
            if !state.htup.get().is_null() {
                pfree(state.htup.get().cast());
            }
            {
                let hit = form_tuple(scan, false, layout.iscan_hitupdesc, vp, np)?;
                state.htup.set(hit);
                scan.as_ptr().byte_add(layout.iscan_hitup).cast::<*mut c_void>().write(hit);
            }
            if !from_slab {
                MemoryContextReset(ordered.rowcx);
            }
        }
        Ok(())
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) sift_f2as_pg_scan_sort_put_row(state: &ScanState, schema: &CSiftColSchema, key: u64, views: &[CColView], r_idx: c_int,) -> Result<(), SiftError> => {
    {
        f2_sort_put_slot_row(
            state,
            schema,
            views,
            r_idx,
            &mut *state.sort.get(),
            &*state.put.get().cast::<sift_abi::HostSlot>(),
            (state.rowcx.get()).as_ref(),
            key,
            0,
            None,
        )
    }
    };
}
/* ---- Call sink, col_keys, lead_range, amcanreturn, returned_tuple ---- */
fn call_sink(s: &sift_abi::HostF2Scan, sink: impl FnOnce()) {
    unsafe {
        let caller_cx = ScanState::of(s).caller_cx.get();
        let _mcxt = (!caller_cx.is_null()).then(|| sift_pg_base::pg::PgMcxtGuard::switch(caller_cx));

        sink();
    }
}
pub unsafe fn sift_f2_call_sink(s: *mut sift_abi::HostF2Scan, b: *const CF2Batch) {
    unsafe {
        let state = ScanState::of(&*s.cast());
        let mut r = expr::F2AsConsume {
            callback: crate::common::host_arg(state.sink.get()),
            context: state.sink_arg.get().cast(),
            row: crate::common::host_arg(b),
        };
        call_sink(&*s, || pg_global::call(|eb| sift_f2as_consume(&mut r, eb)));
    }
}
pub unsafe extern "C" fn sift_f2_call_part_sink(
    s: &sift_abi::HostF2Scan,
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
        call_sink(s, || pg_global::call(|eb| sift_f2as_sink(&mut r, eb)));
        r.accepted
    }
}
crate::scan::pg_safe_fns! {
    pub sift_r3_pg_scan_col_keys(index: &HostRel) -> Result<CColKeys, SiftError> => {
    {
        let Some(r_rel) = private_relation(index)? else {
            return Ok(sift_pg_base::zero::FromZeros::new_zeroed());
        };
        let rr_fields = crate::common::relation_fields(index)?;
        let prefix = &*r_rel.cast::<CSiftColRelPrefix>();
        let schema = &*prefix.schema.cast::<CSiftColSchema>();
        let cbs = cbs_main();
        let kl_fn: unsafe extern "C" fn(*const c_void, c_int, *const c_char, c_int) -> c_int =
            *(&raw const cbs[8]).cast();

        Ok(CColKeys {
            defs: schema.cols_ptr().cast(),
            ndefs: schema.ncols_raw(),
            first: prefix.first,
            idesc: rr_fields.descriptor.cast(),
            bare_bytea: false,
            whole_jsonb: false,
            infix: true,
            key_leaf: Some(kl_fn),
            key_leaf_arg: index.as_ptr().cast(),
            recheck: false,
        })
    }
    };
}
crate::scan::pg_safe_fns! {
    spec_int_keys_rs(sp: &CSiftPartSpec) -> c_int => {
        sift_pg_base::guard::opt_slice(sp.sort_cols, sp.nsort.max(0) as usize)
            .iter()
            .take_while(|&&col| {
                sift_pg_base::guard::opt_slice(sp.kinds, col as usize + 1).last().copied().unwrap_or(0) as u32
                    == sift_abi::agg::SIFT_CELL_INT
            })
            .count() as c_int
    };
}
pub unsafe extern "C" fn sift_f2_scan_lead_range(
    index: *mut HostRel,
    keys: *const ScanKeyData,
    nkeys: c_int,
) -> CSiftF2KeyRange {
    unsafe {
        let mut out: CSiftF2KeyRange = sift_pg_base::zero::FromZeros::new_zeroed();

        pg_global::result(|| {
            let mut fr_ptr1: *mut u8 = ptr::null_mut();
            pg_try(|eb| scan::sift_pg_f2scan_f2_rel(index.cast(), (&raw mut fr_ptr1).cast(), eb))?;
            let mut ck = sift_r3_pg_scan_col_keys(&*index)?;
            let f_rel = &*fr_ptr1.cast::<sift_pg_table::types::CSiftF2Rel>();
            if spec_int_keys_rs(&f_rel.spec) > 0 {
                let kc0 = i32::from(f_rel.key_cols()[0]);
                for sk in sift_pg_base::guard::opt_slice(keys, nkeys.max(0) as usize) {
                    let attno = sk.sk_attno as usize;
                    if sift_pg_base::guard::opt_slice(ck.first, attno + 1).last().copied() == Some(kc0) {
                        let mut pred = [0u8; 5 * 32];
                        let mut kp = expr::F2AsColPreds {
                            count: 1,
                            spec: crate::common::host_arg(ptr::from_ref(sk)),
                            predicates: pred.as_mut_ptr().cast(),
                            keys: (&raw mut ck).cast(),
                            ..Default::default()
                        };
                        pg_try(|eb| sift_f2as_col_preds(&mut kp, eb))?;
                        if kp.valid {
                            let mut ks = [0u8; 1816];
                            let mut kr = expr::F2AsKeySet {
                                count: 1,
                                relation: index.cast(),
                                spec: fr_ptr1.cast(),
                                predicates: pred.as_mut_ptr().cast(),
                                keys: ks.as_mut_ptr().cast(),
                                ..Default::default()
                            };
                            pg_try(|eb| sift_f2as_key_set(&mut kr, eb))?;
                            if kr.valid {
                                sift_pg_base::guard::copy_opt(
                                    ks[1688..1792].as_ptr(),
                                    (&raw mut out).cast::<u8>(),
                                    104,
                                );
                            }
                        }
                        break;
                    }
                }
            }
            Ok(())
        });

        out
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) f2_amcanreturn_err(index: &HostRel, attno: c_int) -> Result<bool, SiftError> => {
        if sift_index_known_out(index.as_ptr()) {
            return Ok(false);
        }
        let Some(r_rel) = private_relation(index)? else {
            return Ok(false);
        };
        let att = attno as usize;
        let first: *const c_int = (*r_rel.cast::<CSiftColRelPrefix>()).first;
        let col_rel = &*r_rel.cast::<sift_pg_col::am::index_options::CSiftColRel>();
        let leaf = sift_pg_base::guard::opt_slice(first, att + 1)[att] as usize;
        let d = &sift_pg_base::guard::opt_slice(col_rel.meta.cols.cast::<CColDef>(), leaf + 1)[leaf];
        if d.r#type == SIFT_COLT_OTHER {
            Ok(sift_pg_base::guard::opt_slice(col_rel.ret, att + 1)[att]
                && sift_pg_base::guard::opt_slice(col_rel.nleaves, att + 1)[att] == 1
                && !d.path.is_null()
                && *d.path == 0)
        } else {
            let mut ar_flag0: bool = Default::default();
            pg_try(|eb| scan::sift_pg_f2scan_col_amcanreturn(index.as_ptr().cast(), &raw mut ar_flag0, attno, eb))?;
            Ok(ar_flag0)
        }
    };
}
pub unsafe extern "C" fn sift_f2_amcanreturn(index: *mut HostRel, attno: c_int) -> bool {
    let mut r = false;
    unsafe {
        pg_global::result(|| {
            r = f2_amcanreturn_err(&*index, attno)?;
            Ok(())
        });
    }
    r
}
pub extern "C" fn sift_f2_returned_tuple(scan: &sift_abi::HostIndexScan, s: &F2Scan) -> *mut HeapTupleData {
    unsafe {
        let state = ScanState::of(&*ptr::from_ref(s).cast());
        let nret = state.nret.get();
        let htup = state.htup.get();
        if nret == 0 && !htup.is_null() {
            return htup.cast();
        }
        let mut res = ptr::null_mut();

        pg_global::result(|| {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(state.cx.get());
            let mut vals = [0usize; 32];
            let mut nulls = [true; 32];
            if nret > 0 {
                let slot = &*state.get.get().cast::<sift_abi::HostSlot>();
                returned_values(state, slot, &mut vals, &mut nulls)?;
            }
            if !htup.is_null() {
                pfree(htup.cast());
            }
            res = form_tuple(&*ptr::from_ref(scan).cast(), false, pg_layout().iscan_hitupdesc, &vals, &nulls)?;
            state.htup.set(res.cast());
            drop(_old_mcxt);
            Ok(())
        });

        res.cast()
    }
}
crate::scan::pg_safe_fns! {
    private_relation(index: &HostRel) -> Result<Option<*mut c_void>, SiftError> => {
    let mut result = core::ptr::null_mut();
    pg_try(|err| {
        scan::sift_pg_f2scan_col_rel_private(index.as_ptr().cast(), &mut result, core::ptr::null_mut(), false, err)
    })?;
    Ok((!result.is_null()).then_some(result.cast()))
    };
}
