use crate::am::col_opts::sift_rs_key_order_parse;
use crate::common::cstr_str;
use crate::host::{
    mcxt_delete, pg_mcxt_parent, sift_key_from_tid, sift_key_to_tid, sift_mem_end, sift_mem_used,
    sift_rs_r3_mem_init,
};
use crate::types::{CF1IndexDelItem, rd_at, wr_at};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_base::pg::externs::{bms_free, bms_is_member};
use sift_pg_base::sys::{self, pg_layout};
unsafe extern "C" {
    static SnapshotAnyData: c_void;
}
#[repr(C)]
pub(crate) struct BuildSnapshotRs {
    cx: *mut sift_abi::HostMemCtx,
    _cleanup: [u8; 24],
    blocks: u64,
    scans: u64,
    snapshot: *mut sift_abi::HostSnap,
}
unsafe fn scan_count(heap: *const sift_abi::HostRel) -> u64 {
    let stats: *const c_void = unsafe { rd_at(heap, pg_layout().relation_stats) };
    if stats.is_null() {
        0
    } else {
        unsafe { rd_at(stats, pg_layout().stat_scans) }
    }
}
#[cfg(feature = "testing")]
pub(crate) unsafe fn report_validation(
    heap: *mut sift_abi::HostRel,
    build: *const BuildSnapshotRs,
    workers: u64,
) {
    unsafe {
        let b = &*build;
        let blocks = workers + crate::host::sift_f2_validation_heap_blocks(heap) - b.blocks;
        let scans = scan_count(heap.cast()) - b.scans;
        let msg = format!("sift validation counters: blocks={blocks} leader_scans={scans}\0");
        crate::common::sift_tbl_f2_pg_log(14, msg.as_ptr().cast());
    }
}
pub fn fast_q_ext(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> Option<u64> {
    unsafe {
        match op {
            26 => {
                let b = &mut *p1.cast_mut().cast::<BuildSnapshotRs>();
                b.blocks = i0 as u64;
                b.scans = scan_count(p0.cast());
                Some(0)
            }
            _ => None,
        }
    }
}
pub fn resolve_major(rel: *mut sift_abi::HostRel) -> Result<u64, SiftError> {
    crate::host::direct_stor_op(rel).map(u64::from)
}
#[derive(Debug, Default)]
pub struct ParseOrder {
    pub count: i64,
    pub syntax: *mut c_void,
}
pub fn parse_order(
    spec: *mut sift_abi::handles::SiftAggSpec,
    items: *mut c_void,
) -> Result<ParseOrder, SiftError> {
    unsafe {
        let mut output: ParseOrder = Default::default();
        {
            let mut n: c_int = 0;
            let mut syn = ptr::null();
            let r = sift_rs_key_order_parse(spec.cast(), items.cast(), &mut n, true, &mut syn);
            output.syntax = syn.cast_mut().cast();
            output.count = i64::from(n);
            r
        }?;
        Ok(output)
    }
}
#[derive(Debug, Default)]
pub struct ReplicaIdentity {
    pub attrs: *mut c_void,
    pub identity: u64,
    pub natts: u64,
}
pub fn replica_identity(relation: *mut sift_abi::HostRel) -> Result<ReplicaIdentity, SiftError> {
    unsafe {
        let mut output: ReplicaIdentity = Default::default();
        {
            let rel = relation;
            let rd_rel: *const c_void = rd_at(rel, pg_layout().relation_class);
            let desc: *const c_void = rd_at(rel, pg_layout().relation_desc);
            let ri = rd_at::<u8>(rd_rel, pg_layout().class_replident);
            output.natts = u64::from(sys::pg_tupdesc_natts(desc.cast()) as u32);
            let res = if ri == b'd' || ri == b'i' {
                crate::f2::pg::identity_attrs(rel.cast()).map(|r| {
                    output.attrs = r.cast();
                })
            } else {
                output.attrs = ptr::null_mut();
                Ok(())
            };
            output.identity = u64::from(ri);
            res
        }?;
        Ok(output)
    }
}
pub fn put_option(
    fc: *mut c_void,
    setting: *mut c_void,
    value: *mut c_void,
    source: *mut c_void,
    datum: u64,
) -> Result<(), SiftError> {
    let mut v = [datum as usize, 0, 0, 0];
    let nl = [false, setting.is_null(), false, source.is_null()];
    let res: Result<(), SiftError> = (|| {
        if !setting.is_null() {
            v[1] = crate::f2::pg::text_datum(setting.cast())?;
        }
        v[2] = crate::f2::pg::text_datum(value.cast())?;
        if !source.is_null() {
            v[3] = crate::f2::pg::text_datum(source.cast())?;
        }
        crate::f2::pg::put_values(
            fc.cast(),
            v.as_mut_ptr().cast(),
            nl.as_ptr().cast_mut().cast(),
        )?;
        Ok(())
    })();
    res
}
pub(crate) fn set_snapshot(
    build: *mut BuildSnapshotRs,
    input_snapshot: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let b = &mut *build;
        b.snapshot = input_snapshot.cast();
        Ok(())
    }
}
pub(crate) fn delete_build(build: *mut BuildSnapshotRs) -> Result<(), SiftError> {
    unsafe {
        let b = &*build.cast::<BuildSnapshotRs>();
        let parent = pg_mcxt_parent(b.cx);
        let mut held = [0u8; 160];
        let r = sift_rs_r3_mem_init(
            held.as_mut_ptr().cast(),
            c"concurrent validation".as_ptr(),
            parent,
            false,
            1,
            1,
            1,
        );
        if r.is_ok() {
            let _ = sift_mem_used(held.as_mut_ptr().cast());
            sift_mem_end(held.as_mut_ptr().cast());
        }
        let d = mcxt_delete(b.cx);
        r.and(d)
    }
}
pub fn form_index_tuple(
    desc: *mut sift_abi::PgTupleDesc,
    values: *mut c_void,
    nulls: *mut c_void,
    tid: CItemPointerData,
    relid: u32,
) -> Result<*mut c_void, SiftError> {
    let tuple = crate::f2::pg::form_tuple(desc.cast(), values.cast(), nulls.cast())?;
    unsafe {
        wr_at(tuple, pg_layout().heap_self, tid);
        wr_at(tuple, pg_layout().heap_table, relid);
    }
    Ok(tuple.cast())
}
pub fn deform_heap(
    tuple: *mut c_void,
    desc: *mut sift_abi::PgTupleDesc,
    values: *mut c_void,
    nulls: *mut c_void,
) -> Result<(), SiftError> {
    let r = crate::f2::pg::deform_tuple(desc.cast(), tuple.cast(), values.cast(), nulls.cast());
    r.map(|_| ())
}
pub fn integer_row(count: i64, fc: *mut c_void, data: *mut u8) -> Result<u64, SiftError> {
    unsafe {
        let mut output: u64 = Default::default();
        {
            let n = (count as usize).min(8);
            let vals = data.cast::<i64>();
            let mut v = [0usize; 8];
            let nl = [false; 8];
            for k in 0..n {
                v[k] = (*vals.add(k)) as usize;
            }
            crate::f2::pg::result_row(
                fc.cast(),
                v.as_mut_ptr().cast(),
                nl.as_ptr().cast_mut().cast(),
            )
            .map(|r| {
                output = r as u64;
            })
        }?;
        Ok(output)
    }
}
pub fn hot_unchanged(
    relation: *mut sift_abi::HostRel,
    attrs: *mut c_void,
    old_tuple: *mut c_void,
    new_tuple: *mut c_void,
) -> Result<u64, SiftError> {
    unsafe {
        let rel = relation;
        let bms = attrs;
        let oldt = old_tuple;
        let mt = new_tuple;
        let mut hot = true;
        for attr in sift_pg_base::pg::ast::bms_iter(bms.cast()) {
            let an = attr - 7;
            if an <= 0 {
                hot = false;
                break;
            }
            match crate::f2::pg::attr_equal(rel.cast(), oldt.cast(), mt.cast(), an as i16) {
                Ok(r) => {
                    hot = r;
                    if !hot {
                        break;
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(u64::from(hot))
    }
}
#[derive(Debug, Default)]
pub struct IndexBuild {
    pub estate: *mut sift_abi::PgExecutorState,
    pub context: *mut sift_abi::HostMemCtx,
    pub slot: *mut sift_abi::HostSlot,
    pub snapshot: *mut sift_abi::HostSnap,
    pub attrs: *mut c_void,
    pub temporary: u64,
    pub mvcc: u64,
    pub oldest: u64,
}
pub fn index_build(
    relation: *mut sift_abi::HostRel,
    info: *mut sift_abi::PgIndexInfo,
    scan: *mut sift_abi::HostIndexScan,
) -> Result<IndexBuild, SiftError> {
    unsafe {
        let mut output: IndexBuild = Default::default();
        {
            let tbl = relation;
            let ii = info;
            let sc = scan;
            let res: Result<(), SiftError> = (|| {
                let base = crate::f2::pg::prepare_executor(tbl.cast(), ii.cast())?;
                let mut attrs = crate::f2::pg::index_attrs(ii.cast())?;
                if !attrs.is_null() && bms_is_member(7, attrs.cast()) {
                    bms_free(attrs.cast());
                    attrs = ptr::null_mut();
                }
                let conc = rd_at::<bool>(ii, pg_layout().index_concurrent);
                let (sn, temp) = if !sc.is_null() {
                    (rd_at::<*mut c_void>(sc, pg_layout().scan_snapshot), false)
                } else if conc {
                    let ts = crate::f2::pg::transaction_snapshot()?;
                    let reg = crate::f2::pg::register_snapshot(ts.cast())?;
                    (reg.cast(), true)
                } else {
                    ((&raw const SnapshotAnyData).cast_mut(), false)
                };
                let mvcc = rd_at::<c_int>(sn, pg_layout().snap_type) == pg_layout().snapshot_mvcc;
                let oldest = if sn == (&raw const SnapshotAnyData).cast_mut() {
                    crate::f2::pg::oldest_xid(tbl.cast())? as u64
                } else {
                    0
                };
                output.estate = base.estate;
                output.context = base.context.cast();
                output.slot = base.slot.cast();
                output.snapshot = sn.cast();
                output.attrs = attrs.cast();
                output.temporary = u64::from(temp);
                output.mvcc = u64::from(mvcc);
                output.oldest = oldest;
                Ok(())
            })();
            res
        }?;
        Ok(output)
    }
}
pub fn vacuum_truncate(relation: *mut sift_abi::HostRel) -> Result<u64, SiftError> {
    unsafe {
        let mut output: u64 = Default::default();
        {
            let relid = u64::from(rd_at::<u32>(relation, pg_layout().relation_id));
            let res = (|| -> Result<bool, SiftError> {
                let lst = crate::f2::pg::reloptions(relid as u32)?;
                let mut trunc = true;
                let len = if lst.is_null() {
                    0
                } else {
                    rd_at::<c_int>(lst, pg_layout().list_length).max(0) as usize
                };
                let elems: *const *mut c_void = if len > 0 {
                    rd_at(lst, pg_layout().list_elements)
                } else {
                    ptr::null()
                };
                for &de in sift_pg_base::guard::opt_slice(elems, len) {
                    let nsp: *const c_void = rd_at(de, pg_layout().def_namespace);
                    let nm: *const c_char = rd_at(de, pg_layout().def_name);
                    if nsp.is_null() && !nm.is_null() && cstr_str(nm) == "vacuum_truncate" {
                        trunc = crate::f2::pg::def_bool(de.cast())?;
                    }
                }
                Ok(trunc)
            })();
            res.map(|v| {
                output = u64::from(v);
            })
        }?;
        Ok(output)
    }
}
#[derive(Debug, Default)]
pub struct SortKeys {
    pub sort: *mut c_void,
    pub slot: *mut sift_abi::HostSlot,
}
pub fn sort_keys(
    count: i64,
    relation: *mut sift_abi::HostRel,
    keys: *mut c_void,
) -> Result<SortKeys, SiftError> {
    unsafe {
        let mut output: SortKeys = Default::default();
        {
            let desc: *mut c_void = rd_at(relation, pg_layout().relation_desc);
            let att = keys.cast::<i16>();
            let nk = count as usize;
            let mut ops = [0u32; 8];
            let mut colls = [0u32; 8];
            let res: Result<(), SiftError> = (|| {
                for i in 0..nk {
                    let an = (*att.add(i) - 1) as usize;
                    let at = sys::pg_tupdesc_full_attr(desc.cast(), an);
                    let tid = sys::pg_att_type(at);
                    ops[i] = crate::f2::pg::less_operator(tid)?;
                    colls[i] = sys::pg_att_collation(at);
                }
                let r = crate::f2::pg::heap_sort(
                    desc.cast(),
                    att.cast(),
                    ops.as_mut_ptr().cast(),
                    colls.as_mut_ptr().cast(),
                    nk as i32,
                )?;
                output.sort = r.sort.cast();
                output.slot = r.slot.cast();
                Ok(())
            })();
            res
        }?;
        Ok(output)
    }
}
pub fn sort_finish(
    relation: *mut sift_abi::HostRel,
    scan: *mut sift_abi::HostIndexScan,
    sort: *mut c_void,
    slot: *mut sift_abi::HostSlot,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let mut output: *mut c_void = Default::default();
        {
            let desc: *mut c_void = rd_at(relation, pg_layout().relation_desc);
            let res = (|| -> Result<(), SiftError> {
                crate::f2::pg::finish_scan(scan.cast(), sort.cast())?;
                crate::f2::pg::drop_slot(slot.cast())?;
                let sl = crate::f2::pg::minimal_slot(desc.cast())?;
                output = sl.cast();
                Ok(())
            })();
            res
        }?;
        Ok(output)
    }
}
#[derive(Debug, Default)]
pub struct NextRow {
    pub found: u64,
    pub key: u64,
}
pub fn next_row(
    scan: *mut sift_abi::HostIndexScan,
    slot: *mut sift_abi::HostSlot,
) -> Result<NextRow, SiftError> {
    unsafe {
        let mut output: NextRow = Default::default();
        {
            let sl = slot;
            crate::f2::pg::next_slot(scan.cast(), sl.cast()).map(|r| {
                output.found = r as u64;
                output.key = if (r as u64) != 0 {
                    sift_key_from_tid(sl.cast::<u8>().add(pg_layout().slot_tid).cast())
                } else {
                    0
                };
            })
        }?;
        Ok(output)
    }
}
pub fn broken_chain(info: *mut sift_abi::PgIndexInfo) -> Result<(), SiftError> {
    unsafe {
        wr_at::<bool>(info, pg_layout().index_broken, true);
        Ok(())
    }
}
#[derive(Debug, Default)]
pub struct DeleteState {
    pub count: i64,
    pub space: i64,
    pub bottomup: u64,
}
pub fn delete_state(state: *mut c_void) -> Result<DeleteState, SiftError> {
    unsafe {
        let mut output: DeleteState = Default::default();
        let ds = state;
        output.count = i64::from(rd_at::<c_int>(ds, pg_layout().del_count));
        output.space = i64::from(rd_at::<c_int>(ds, pg_layout().del_space));
        output.bottomup = u64::from(rd_at::<bool>(ds, pg_layout().del_bottomup));
        Ok(output)
    }
}
pub fn delete_items(state: *mut c_void, items: *mut CF1IndexDelItem) -> Result<(), SiftError> {
    unsafe {
        let ds = state;
        let it = items;
        let n = rd_at::<c_int>(ds, pg_layout().del_count).max(0) as usize;
        let deltids: *const u8 = rd_at(ds, pg_layout().del_tids);
        let status: *const u8 = rd_at(ds, pg_layout().del_status);
        for i in 0..n {
            let d_p = deltids.add(i * pg_layout().size_tm_indexdelete);
            let id = rd_at::<u16>(d_p, pg_layout().del_id);
            let st_p = status.add(usize::from(id) * pg_layout().size_tm_indexstatus);
            *it.add(i) = CF1IndexDelItem {
                key: sift_key_from_tid(d_p.add(pg_layout().del_tid).cast()),
                id: i32::from(id),
                freespace: i32::from(rd_at::<u16>(st_p, pg_layout().status_space)),
                knowndeletable: rd_at::<bool>(st_p, pg_layout().status_known),
                _pad: [0; 7],
            };
        }
        Ok(())
    }
}
pub fn apply_delete(
    count: i64,
    state: *mut c_void,
    items: *mut CF1IndexDelItem,
    len: u64,
) -> Result<(), SiftError> {
    unsafe {
        let ds = state;
        let it = items;
        let deltids: *mut u8 = rd_at(ds, pg_layout().del_tids);
        let status: *mut u8 = rd_at(ds, pg_layout().del_status);
        for (i, &item) in sift_pg_base::guard::opt_slice(it, len as usize)
            .iter()
            .enumerate()
        {
            let d_p = deltids.add(i * pg_layout().size_tm_indexdelete);
            sift_key_to_tid(item.key, d_p.add(pg_layout().del_tid).cast());
            wr_at::<u16>(d_p, pg_layout().del_id, item.id as u16);
            wr_at::<bool>(
                status.add((item.id as usize) * pg_layout().size_tm_indexstatus),
                pg_layout().status_known,
                item.knowndeletable,
            );
        }
        wr_at::<c_int>(ds, pg_layout().del_count, count as i32);
        Ok(())
    }
}
pub fn drop_sort(sort: *mut c_void, slot: *mut sift_abi::HostSlot) -> Result<(), SiftError> {
    let r1 = crate::f2::pg::drop_slot(slot.cast());
    let r2 = crate::f2::pg::end_sort(sort.cast());
    r1.and(r2).map(|_| ())
}
pub fn put_root(
    sort: *mut c_void,
    slot: *mut sift_abi::HostSlot,
    root: u64,
    own: u64,
) -> Result<(), SiftError> {
    unsafe {
        let put = slot;
        let res = crate::f2::pg::clear_slot(put.cast()).and_then(|_| {
            let vals: *mut u64 = rd_at(put, pg_layout().slot_values);
            let isn: *mut bool = rd_at(put, pg_layout().slot_isnull);
            *vals = root;
            *vals.add(1) = own;
            *isn = false;
            *isn.add(1) = false;
            crate::f2::pg::store_virtual(put.cast())?;
            crate::f2::pg::put_slot(sort.cast(), put.cast(), ptr::null_mut())
        });
        res.map(|_| ())
    }
}
pub fn drop_roots(
    input: *mut c_void,
    output: *mut c_void,
    sort: *mut c_void,
) -> Result<(), SiftError> {
    let r1 = crate::f2::pg::drop_slot(input.cast());
    let r2 = crate::f2::pg::drop_slot(output.cast());
    let r3 = crate::f2::pg::end_sort(sort.cast());
    r1.and(r2).and(r3).map(|_| ())
}
pub fn has_triggers(relation: *mut sift_abi::HostRel) -> Result<u64, SiftError> {
    unsafe {
        Ok(u64::from(
            !rd_at::<*mut c_void>(relation, pg_layout().relation_triggers).is_null(),
        ))
    }
}
pub fn load_restrictions(
    relation: *mut sift_abi::HostRel,
    parallel: bool,
) -> Result<u64, SiftError> {
    unsafe {
        let rel = relation;
        let par = parallel;
        let rd_rel: *const c_void = rd_at(rel, pg_layout().relation_class);
        if par && rd_at::<bool>(rd_rel, pg_layout().class_hastriggers) {
            return Ok(1);
        }
        let desc: *const c_void = rd_at(rel, pg_layout().relation_desc);
        let natts = sys::pg_tupdesc_natts(desc.cast()).max(0) as usize;
        for i in 0..natts {
            let at = sys::pg_tupdesc_full_attr(desc.cast(), i);
            if par {
                if rd_at::<u8>(at, pg_layout().att_identity) != 0 {
                    return Ok(1);
                }
            } else if !sys::pg_att_isdropped(at) {
                let tid = sys::pg_att_type(at);
                if crate::f2::pg::is_domain(tid)? {
                    return Ok(1);
                }
            }
        }
        let constr: *const c_void = rd_at(desc, pg_layout().desc_constr);
        if !constr.is_null() {
            let ndef = rd_at::<u16>(constr, pg_layout().constr_ndef) as usize;
            let defval: *const u8 = rd_at(constr, pg_layout().constr_defs);
            for i in 0..ndef {
                let adbin: *mut c_void = rd_at(
                    defval.add(i * pg_layout().size_attrdefault),
                    pg_layout().default_expr,
                );
                if crate::f2::pg::calls_function(adbin.cast(), par)? {
                    return Ok(1);
                }
            }
            let nchk = rd_at::<u16>(constr, pg_layout().constr_ncheck) as usize;
            let chk: *const u8 = rd_at(constr, pg_layout().constr_checks);
            for i in 0..nchk {
                let ccbin: *mut c_void = rd_at(
                    chk.add(i * pg_layout().size_constrcheck),
                    pg_layout().check_expr,
                );
                if crate::f2::pg::calls_function(ccbin.cast(), par)? {
                    return Ok(1);
                }
            }
        }
        let ixs = crate::f2::pg::index_list(rel.cast())?;
        let len =
            crate::f2::leaf::tbl_q(crate::f2::leaf::Q_UTIL_LIST_LEN, ixs.cast(), ptr::null(), 0);
        for i in 0..len {
            let oid = crate::f2::leaf::tbl_q(
                crate::f2::leaf::Q_UTIL_LIST_NTH_OID,
                ixs.cast(),
                ptr::null(),
                i as i64,
            );
            let code = crate::f2::pg::index_restrictions(oid as u32, par)?;
            if code != 0 {
                return Ok(code as u64);
            }
        }
        Ok(0)
    }
}
pub fn prepare_connect(parse: *mut c_void) -> Result<(), SiftError> {
    unsafe { crate::col_am::lock::sift_rs_col_prepare_connect(parse) }
}
