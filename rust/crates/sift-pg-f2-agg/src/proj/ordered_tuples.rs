use crate::common::{MemoryContextReset, pfree};
use crate::leaf::pg::CF2Batch;
use crate::leaf::pg_req::{
    cbs_main, expr, f2_attr_info, f2_mcxt_switch, f2_slot_op, scan, sift_f2as_col_preds,
    sift_f2as_consume, sift_f2as_key_set, sift_f2as_sink, sift_f2as_slot_action,
    sift_f2as_sort_action, sift_f2as_sort_get, sift_f2as_sort_put, sift_f2as_tuple_form,
    sift_f2as_tuple_free,
};
use crate::proj::ord::{CSiftF2KeyRange, f2_sort_alloc_state, f2_view_datum_err};
use crate::scan::batch::bridge::CSiftColRelPrefix;
use crate::scan::layout::{IndexScanPrefix, OrderedCursor, OrderedScan, ScanState};
use crate::scan::ord_cursor::COrdRow;
use crate::source::pred::CColView;
use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::col::SIFT_COLT_OTHER;
use sift_abi::handles::{F2Scan, HeapTupleData, ScanKeyData};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_plan_cold::plan::quarantine::orch::sift_index_known_out;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::storage::abi::base::CColDef;
use sift_pg_f2_storage::storage::abi::structs::{CSiftColSchema, CSiftPartDesc, CSiftPartSpec};
use sift_pg_table::col_am::preds_core::CColKeys;
use sift_pg_table::leaf::dispatch::pg_off;
struct F2SortPutSlotRowArgs<'a0> {
    s: *mut c_void,
    schema: *const CSiftColSchema,
    views: *const CColView,
    r_idx: c_int,
    sort: *mut c_void,
    slot: *mut sift_abi::HostSlot,
    rowcx: *mut HostMemCtx,
    key0: u64,
    nkey: c_int,
    row: *const c_void,
    err: &'a0 mut SiftErrBuf,
}
unsafe fn f2_sort_put_slot_row(
    F2SortPutSlotRowArgs {
        s,
        schema,
        views,
        r_idx,
        sort,
        slot,
        rowcx,
        key0,
        nkey,
        row,
        err,
    }: F2SortPutSlotRowArgs<'_>,
) {
    let state = s.cast::<ScanState>();
    unsafe {
        let old = f2_mcxt_switch(rowcx);
        let _ = f2_slot_op(slot, 0, err);
        let (_, sinfo) = expr::read_slot_info(slot.cast(), err);
        let vals = sinfo.values.cast::<usize>();
        let nulls = sinfo.nulls.cast::<bool>();
        *vals = key0 as usize;
        *nulls = false;
        let nret: c_int = (*state).nret;
        let itupdesc = (*state).itupdesc;
        for j in 0..nret.max(0) as usize {
            let rl: c_int = (*state).ret_leaf[j];
            let ra: c_int = (*state).ret_att[j];
            let (_, ar) = f2_attr_info(itupdesc.cast(), ra - 1, err);
            let mut dv = 0usize;
            let ok = {
                f2_view_datum_err(
                    (*schema).cols.add(rl as usize),
                    views.add(rl as usize),
                    r_idx,
                    &mut dv,
                    ar.by_value,
                    ar.length as i16,
                    err,
                )
            };
            {
                *vals.add(j + 1) = dv;
                *nulls.add(j + 1) = !ok;
            }
        }
        if !row.is_null() {
            let header = row.cast::<COrdRow>();
            let knull = (*header).knull;
            for k in 0..nkey.max(0) as usize {
                let kv = (*header).key[k];
                *nulls.add(nret as usize + 1 + k) = ((knull >> k) & 1) != 0;
                *vals.add(nret as usize + 1 + k) = kv as usize;
            }
        }
        let _ = { f2_slot_op(slot, 1, err) };
        let mut pr = expr::F2AsSortPut {
            sort: (sort).cast(),
            slot: (slot).cast(),
        };
        let _ = { sift_f2as_sort_put(&mut pr, err) };
        let _ = { f2_slot_op(slot, 0, err) };
        {
            let _ = f2_mcxt_switch(old);
            MemoryContextReset(rowcx);
        }
    }
}
pub unsafe fn sift_f2as_pg_ord_sort_slot_put(
    os: *mut c_void,
    c: *mut c_void,
    to_slab: bool,
    row: *const c_void,
    b: *const CF2Batch,
    r_idx: c_int,
    err: &mut SiftErrBuf,
) {
    let cursor = c.cast::<OrderedCursor>();
    let ordered = os.cast::<OrderedScan>();
    unsafe {
        let s = (*ordered).s;
        let state = s.cast::<ScanState>();
        let nkey: c_int = (*ordered).nkey;
        if to_slab && ((*cursor).slab_sort).is_null() {
            let pcx: *mut HostMemCtx = (*ordered).pcx;
            let old = f2_mcxt_switch(pcx);
            let sfwd: bool = (*cursor).slab_fwd;
            if let Some((put, get, sort)) = f2_sort_alloc_state(s, os, sfwd, 4, err) {
                (*cursor).slab_put = put;
                (*cursor).slab_get = get;
                (*cursor).slab_sort = sort;
            }
            let _ = { f2_mcxt_switch(old) };
            if crate::common::err_failed(err) {
                return;
            }
        }
        let sort = if to_slab {
            (*cursor).slab_sort
        } else {
            (*state).sort
        };
        let slot: *mut sift_abi::HostSlot = if to_slab {
            (*cursor).slab_put.cast()
        } else {
            (*state).put.cast()
        };
        let rowcx: *mut HostMemCtx = (*ordered).rowcx;
        let schema: *const CSiftColSchema = (*ordered).schema;
        let header = row.cast::<COrdRow>();
        let tid = (*header).tid;
        let maybe = (*header).maybe;
        f2_sort_put_slot_row(F2SortPutSlotRowArgs {
            s,
            schema,
            views: (*b).views,
            r_idx,
            sort,
            slot,
            rowcx,
            key0: (tid << 1) | u64::from(maybe),
            nkey,
            row,
            err,
        });
    }
}
pub unsafe fn sift_f2as_pg_ord_slab_seek(
    os: *mut c_void,
    c: *mut c_void,
    want: i64,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let cursor = c.cast::<OrderedCursor>();
        let ordered = os.cast::<OrderedScan>();
        let mut cur: i64 = (*cursor).slab_cursor;
        let valid: bool = (*cursor).slab_slot_valid;
        if cur == want && valid {
            return;
        }
        let s = (*ordered).s;
        let state = s.cast::<ScanState>();
        let slab_sort = (*cursor).slab_sort;
        let slab_get = (*cursor).slab_get;
        let step = |forward, eb: *mut SiftErrBuf| {
            let mut request = sift_pg_base::req!(expr::F2AsSortGet; forward, sort: slab_sort.cast(), slot: slab_get.cast());
            sift_f2as_sort_get(&mut request, eb) == SiftStatus::Ok
        };
        if cur == want {
            if want == 0 {
                let mut tr = expr::F2AsSortAction {
                    action: 1,
                    sort: (slab_sort).cast(),
                };
                if { sift_f2as_sort_action(&mut tr, err) } != SiftStatus::Ok {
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
        while cur < want {
            if !step(true, err) {
                return;
            }
            cur += 1;
        }
        while cur > want {
            if !step(false, err) {
                return;
            }
            cur -= 1;
        }
        (*cursor).slab_cursor = cur;
        let mut gr = sift_pg_base::req!(expr::F2AsSlotAction; action: 4, slot: slab_get.cast());
        if sift_f2as_slot_action(&mut gr, err) != SiftStatus::Ok {
            return;
        }
        let (_, sinfo) = expr::read_slot_info(slab_get.cast(), err);
        let vals = sinfo.values.cast::<usize>();
        let nulls = sinfo.nulls.cast::<bool>();
        let o = (*cursor).rows.cast::<COrdRow>();
        let t = *vals as u64;
        let nret: c_int = (*state).nret;
        let nkey: c_int = (*ordered).nkey;
        {
            (*o).tid = t >> 1;
            (*o).maybe = (t & 1) as u8;
            (*o).row_idx = 0;
            (*o).retnull = 0;
            let mut knull = 0u8;
            for k in 0..nkey.max(0) as usize {
                let nl = *nulls.add(nret as usize + 1 + k);
                if nl {
                    knull |= 1u8 << k;
                }
                (*o).key[k] = if nl {
                    0i64
                } else {
                    *vals.add(nret as usize + 1 + k) as i64
                };
            }
            (*o).knull = knull;
            (*cursor).slab_slot_valid = true;
        }
    }
}
unsafe fn publish_tuple(
    scan: *mut sift_abi::HostF2Scan,
    slot: *mut *mut c_void,
    field: usize,
    tuple: *mut c_void,
) {
    unsafe {
        *slot = tuple;
        scan.byte_add(pg_off::get(field))
            .cast::<*mut c_void>()
            .write(tuple);
    }
}
unsafe fn form_tuple(
    scan: *mut sift_abi::HostIndexScan,
    index_only: bool,
    desc: usize,
    vp: *const usize,
    np: *const bool,
    err: *mut SiftErrBuf,
) -> Option<*mut c_void> {
    unsafe {
        let desc = scan
            .byte_add(pg_off::get(desc))
            .cast::<*mut c_void>()
            .read();
        let mut fr = sift_pg_base::req!(expr::F2AsTupleForm; is_index: index_only, descriptor: desc.cast(), values: vp.cast_mut().cast(), nulls: np.cast_mut().cast());
        (sift_f2as_tuple_form(&mut fr, err) == SiftStatus::Ok).then(|| fr.tuple.cast())
    }
}
#[derive(Debug)]
pub struct SiftF2asPgOrdFormTupleArgs<'a0> {
    pub scan: *mut sift_abi::HostIndexScan,
    pub os: *mut c_void,
    pub c: *mut c_void,
    pub vals_in: *const u64,
    pub nulls_in: *const bool,
    pub tid: u64,
    pub maybe: bool,
    pub from_slab: bool,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_f2as_pg_ord_form_tuple(
    SiftF2asPgOrdFormTupleArgs {
        scan,
        os,
        c,
        vals_in,
        nulls_in,
        tid,
        maybe,
        from_slab,
        err,
    }: SiftF2asPgOrdFormTupleArgs<'_>,
) {
    let cursor = c.cast::<OrderedCursor>();
    let ordered = os.cast::<OrderedScan>();
    let index_scan = scan.cast::<IndexScanPrefix>();
    unsafe {
        let blk = (tid >> 16) as u32;
        let off = (tid & 0xffff) as u16;
        let tid_off = pg_off::get(pg_off::ISCAN_HEAPTID);
        let recheck_off = pg_off::get(pg_off::ISCAN_RECHECK);
        scan.byte_add(tid_off)
            .cast::<[u16; 3]>()
            .write([(blk >> 16) as u16, blk as u16, off]);
        scan.byte_add(recheck_off).cast::<bool>().write(maybe);
        let want_itup: bool = (*index_scan).want_itup;
        if !want_itup {
            return;
        }
        let s = (*ordered).s;
        let state = s.cast::<ScanState>();
        let scx: *mut HostMemCtx = (*state).cx;
        let old = f2_mcxt_switch(scx);
        let mut vals = [0usize; 32];
        let mut nulls = [true; 32];
        let (vp, np) = if from_slab {
            let slab_get = (*cursor).slab_get;
            let (_, sinfo) = expr::read_slot_info(slab_get.cast(), err);
            let sv = sinfo.values.cast::<usize>();
            let sn = sinfo.nulls.cast::<bool>();
            let nret: c_int = (*state).nret;
            for j in 0..nret.max(0) as usize {
                let ra: c_int = (*state).ret_att[j];
                let idx = (ra - 1) as usize;
                vals[idx] = *sv.add(j + 1);
                nulls[idx] = *sn.add(j + 1);
            }
            (vals.as_ptr(), nulls.as_ptr())
        } else {
            (vals_in.cast::<usize>(), nulls_in)
        };
        let itup_ok: bool = (*ordered).itup_ok;
        if itup_ok {
            let prev = (*ordered).itup;
            if !prev.is_null() {
                {
                    pfree(prev.cast())
                };
            }
            if let Some(it) = form_tuple(scan, true, pg_off::ISCAN_ITUPDESC, vp, np, err) {
                publish_tuple(
                    scan.cast(),
                    &raw mut (*ordered).itup,
                    pg_off::ISCAN_ITUP,
                    it,
                );
                ptr::copy_nonoverlapping(scan.cast::<u8>().add(tid_off), it.cast::<u8>(), 6);
            }
        } else {
            let prev = (*state).htup;
            if !prev.is_null() {
                let mut hr = expr::F2AsTupleFree {
                    tuple: (prev).cast(),
                };
                let _ = { sift_f2as_tuple_free(&mut hr, err) };
            }
            if let Some(hit) = form_tuple(scan, false, pg_off::ISCAN_HITUPDESC, vp, np, err) {
                publish_tuple(
                    scan.cast(),
                    &raw mut (*state).htup,
                    pg_off::ISCAN_HITUP,
                    hit,
                );
            }
            if !from_slab {
                let rowcx: *mut HostMemCtx = (*ordered).rowcx;
                MemoryContextReset(rowcx);
            }
        }
        let _ = { f2_mcxt_switch(old) };
    }
}
pub unsafe fn sift_f2as_pg_scan_sort_put_row(
    s: *mut c_void,
    schema: *const sift_abi::handles::SiftColSchema,
    key: u64,
    views: *const c_void,
    r_idx: c_int,
    err: &mut SiftErrBuf,
) {
    let state = s.cast::<ScanState>();
    unsafe {
        f2_sort_put_slot_row(F2SortPutSlotRowArgs {
            s,
            schema: schema.cast(),
            views: views.cast(),
            r_idx,
            sort: (*state).sort,
            slot: (*state).put.cast(),
            rowcx: (*state).rowcx,
            key0: key,
            nkey: 0,
            row: ptr::null(),
            err,
        });
    }
}
/* ---- Call sink, col_keys, lead_range, amcanreturn, returned_tuple ---- */
unsafe fn call_sink<T>(
    s: *mut sift_abi::HostF2Scan,
    request: &mut T,
    sink: unsafe extern "C" fn(*mut T, *mut SiftErrBuf) -> SiftStatus,
) {
    unsafe {
        let state = s.cast::<ScanState>();
        let caller_cx: *mut HostMemCtx = (*state).caller_cx;
        let old = if !caller_cx.is_null() {
            f2_mcxt_switch(caller_cx)
        } else {
            ptr::null_mut()
        };
        {
            pg_global::call(|eb| sink(request, eb));
            if !caller_cx.is_null() {
                let _ = f2_mcxt_switch(old);
            }
        }
    }
}
pub unsafe fn sift_f2_call_sink(s: *mut sift_abi::HostF2Scan, b: *const CF2Batch) {
    unsafe {
        let state = s.cast::<ScanState>();
        let mut r = expr::F2AsConsume {
            callback: (*state).sink.cast_mut().cast(),
            context: (*state).sink_arg.cast(),
            row: b.cast_mut().cast(),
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
        let state = s.cast::<ScanState>();
        let mut r = expr::F2AsSink {
            last: clean,
            callback: (*state).part_sink.cast_mut().cast(),
            context: (*state).sink_arg.cast(),
            part: d.cast_mut().cast(),
            result: tids_unneeded.cast(),
            ..Default::default()
        };
        call_sink(s, &mut r, sift_f2as_sink);
        r.accepted
    }
}
pub unsafe fn sift_r3_pg_scan_col_keys(
    index: *mut HostRel,
    out: *mut CColKeys,
    err: &mut SiftErrBuf,
) {
    let Some(r_rel) = (unsafe { private_relation(index, err) }) else {
        return;
    };
    let (status, rr_fields) =
        unsafe { crate::leaf::pg_req::f2_rel_fields(index.cast(), false, err) };
    if status != SiftStatus::Ok {
        return;
    }
    let schema: *const CSiftColSchema =
        unsafe { (*r_rel.cast::<CSiftColRelPrefix>()).schema.cast() };
    let cbs = { cbs_main() };
    let kl_fn: unsafe extern "C" fn(*const c_void, c_int, *const c_char, c_int) -> c_int =
        unsafe { *(&raw const cbs[10]).cast() };
    unsafe {
        *out = CColKeys {
            defs: (*schema).cols.cast(),
            ndefs: (*schema).ncols,
            first: (*r_rel.cast::<CSiftColRelPrefix>()).first,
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
        let mut n = 0;
        while n < sp.nsort {
            let col = (*sp.sort_cols.add(n as usize)) as usize;
            if (*sp.kinds.add(col)) as u32 != sift_abi::agg::SIFT_CELL_INT {
                break;
            }
            n += 1;
        }
        n
    }
}
pub unsafe extern "C" fn sift_f2_scan_lead_range(
    index: *mut HostRel,
    keys: *const ScanKeyData,
    nkeys: c_int,
) -> CSiftF2KeyRange {
    let mut out: CSiftF2KeyRange = unsafe { core::mem::zeroed() };
    unsafe {
        pg_global::call(|eb| {
            let mut fr_ptr1: *mut u8 = core::ptr::null_mut();
            if scan::sift_pg_f2scan_f2_rel(index.cast(), (&raw mut fr_ptr1).cast(), eb)
                != SiftStatus::Ok
            {
                return crate::common::err_status(eb);
            }
            let mut ck = MaybeUninit::<CColKeys>::zeroed();
            sift_r3_pg_scan_col_keys(index, ck.as_mut_ptr().cast(), eb);
            if crate::common::err_failed(eb) {
                return crate::common::err_status(eb);
            }
            let mut ck = ck.assume_init();
            let f_rel = fr_ptr1.cast::<sift_pg_table::types::CSiftF2Rel>();
            if spec_int_keys_rs(&(*f_rel).spec) > 0 {
                let kc0 = i32::from((*f_rel).key_cols[0]);
                let keys = keys.cast::<sift_pg_f2_scope::scope::unnest::run::abi::CScanKeyData>();
                for i in 0..nkeys.max(0) as usize {
                    let sk = keys.add(i);
                    let attno = (*sk).sk_attno;
                    if *ck.first.add(attno as usize) == kc0 {
                        let mut pred = [0u8; 5 * 32];
                        let mut kp = sift_pg_base::req!(expr::F2AsColPreds; count: 1, spec: (sk.cast_mut()).cast(), predicates: (pred.as_mut_ptr()).cast(), keys: (&raw mut ck).cast());
                        if sift_f2as_col_preds(&mut kp, eb) == SiftStatus::Ok && kp.valid {
                            let mut ks = [0u8; 1816];
                            let mut kr = sift_pg_base::req!(expr::F2AsKeySet; count: 1, relation: (index).cast(), spec: (f_rel).cast(), predicates: (pred.as_mut_ptr()).cast(), keys: (ks.as_mut_ptr()).cast());
                            if sift_f2as_key_set(&mut kr, eb) == SiftStatus::Ok && kr.valid {
                                ptr::copy_nonoverlapping(
                                    ks.as_ptr().add(1688),
                                    (&raw mut out).cast::<u8>(),
                                    104,
                                );
                            }
                        }
                        break;
                    }
                }
            }
            crate::common::err_status(eb)
        });
    }
    out
}
pub(crate) unsafe fn f2_amcanreturn_err(
    index: *mut HostRel,
    attno: c_int,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        if sift_index_known_out(index) {
            return false;
        }
        let Some(r_rel) = ({ private_relation(index, err) }) else {
            return false;
        };
        let first: *const c_int = (*r_rel.cast::<CSiftColRelPrefix>()).first;
        let meta_cols: *const CColDef = (*r_rel
            .cast::<sift_pg_col::am::index_options::CSiftColRel>())
        .meta
        .cols
        .cast();
        let d = &*meta_cols.add(*first.add(attno as usize) as usize);
        if d.r#type == SIFT_COLT_OTHER {
            let ret: *const bool =
                (*r_rel.cast::<sift_pg_col::am::index_options::CSiftColRel>()).ret;
            let nleaves: *const c_int =
                (*r_rel.cast::<sift_pg_col::am::index_options::CSiftColRel>()).nleaves;
            *ret.add(attno as usize)
                && *nleaves.add(attno as usize) == 1
                && !d.path.is_null()
                && *d.path == 0
        } else {
            let mut ar_flag0: bool = Default::default();
            if { scan::sift_pg_f2scan_col_amcanreturn(index.cast(), &raw mut ar_flag0, attno, err) }
                != SiftStatus::Ok
            {
                return false;
            }
            ar_flag0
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
        let state = s.cast::<ScanState>();
        let nret: c_int = (*state).nret;
        let htup = (*state).htup;
        if nret == 0 && !htup.is_null() {
            return htup.cast();
        }
        let mut res = ptr::null_mut();
        {
            pg_global::call(|eb| {
                let scx: *mut HostMemCtx = (*state).cx;
                let old = f2_mcxt_switch(scx);
                let mut vals = [0usize; 32];
                let mut nulls = [true; 32];
                if nret > 0 {
                    let get_slot = (*state).get;
                    let (_, sinfo) = expr::read_slot_info(get_slot.cast(), eb);
                    let sv = sinfo.values.cast::<usize>();
                    let sn = sinfo.nulls.cast::<bool>();
                    for j in 0..nret as usize {
                        let ra: c_int = (*state).ret_att[j];
                        vals[(ra - 1) as usize] = *sv.add(j + 1);
                        nulls[(ra - 1) as usize] = *sn.add(j + 1);
                    }
                }
                if !htup.is_null() {
                    let mut hr = expr::F2AsTupleFree { tuple: htup.cast() };
                    let _ = sift_f2as_tuple_free(&mut hr, eb);
                }
                let mut fr = sift_pg_base::req!(
                    expr::F2AsTupleForm;
                    is_index: false,
                    descriptor: scan.byte_add(pg_off::get(pg_off::ISCAN_HITUPDESC))
                        .cast::<*mut c_void>()
                        .read()
                        .cast(),
                    values: vals.as_mut_ptr().cast(),
                    nulls: nulls.as_mut_ptr().cast()
                );
                if sift_f2as_tuple_form(&mut fr, eb) == SiftStatus::Ok {
                    (*state).htup = fr.tuple.cast();
                    res = fr.tuple.cast();
                }
                let _ = f2_mcxt_switch(old);
                crate::common::err_status(eb)
            });
        }
        res
    }
}
unsafe fn private_relation(index: *mut HostRel, err: *mut SiftErrBuf) -> Option<*mut c_void> {
    let mut result = core::ptr::null_mut();
    let status = unsafe {
        scan::sift_pg_f2scan_col_rel_private(
            index.cast(),
            &mut result,
            core::ptr::null_mut(),
            false,
            err,
        )
    };
    (status == SiftStatus::Ok).then_some(result.cast())
}
