use crate::common::cstr_str;
use crate::f2::pg::{HeapSort, RootSort};
use crate::host::{mcxt_delete, pg_mcxt_parent, sift_key_from_tid, sift_mem_end, sift_mem_used, sift_rs_r3_mem_init};
use crate::types::{rd_at, wr_at};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::externs::{bms_free, bms_is_member};
use sift_pg_base::sys::{self, pg_layout};
use sift_pg_sys::pg::{HeapTupleData, MinimalTupleData, TableScanDescData};
unsafe extern "C" {
    static SnapshotAnyData: c_void;
}
#[repr(C)]
pub(crate) struct BuildSnapshotRs {
    cx: *mut sift_abi::HostMemCtx,
    _cleanup: sift_pg_sys::pg::MemoryContextCallback,
    blocks: u64,
    scans: u64,
    pub(crate) snapshot: *mut sift_abi::HostSnap,
}
#[cfg(feature = "testing")]
fn scan_count(heap: &sift_abi::HostRel) -> u64 {
    unsafe {
        let stats: *const c_void = rd_at(heap.as_ptr(), pg_layout().relation_stats);
        if stats.is_null() { 0 } else { rd_at(stats, pg_layout().stat_scans) }
    }
}
#[cfg(feature = "testing")]
impl BuildSnapshotRs {
    pub(crate) fn note(&mut self, heap: &sift_abi::HostRel) -> Result<(), SiftError> {
        self.blocks = unsafe { crate::host::sift_f2_validation_heap_blocks(heap)? };
        self.scans = scan_count(heap);
        Ok(())
    }
    pub(crate) fn report(&self, heap: &sift_abi::HostRel, workers: u64) -> Result<(), SiftError> {
        unsafe {
            let blocks = workers + crate::host::sift_f2_validation_heap_blocks(heap)? - self.blocks;
            let scans = scan_count(heap) - self.scans;
            let msg = format!("sift validation counters: blocks={blocks} leader_scans={scans}\0");
            crate::common::sift_tbl_f2_pg_log(14, msg.as_ptr().cast());
            Ok(())
        }
    }
}
pub fn resolve_major(rel: &sift_abi::HostRel) -> Result<u64, SiftError> {
    crate::host::direct_stor_op(rel).map(u64::from)
}
pub(crate) enum ReplicaIdentity {
    Nothing,
    Full,
    Key(Vec<bool>),
}
pub(crate) fn replica_identity(relation: &sift_abi::HostRel) -> Result<ReplicaIdentity, SiftError> {
    unsafe {
        let rel = relation.as_ptr();
        let identity = {
            let class: *const c_void = rd_at(rel, pg_layout().relation_class);
            rd_at::<u8>(class, pg_layout().class_replident)
        };
        match identity {
            b'f' => Ok(ReplicaIdentity::Full),
            b'd' | b'i' => {
                let attrs = crate::f2::pg::identity_attrs(rel)?;
                if attrs.is_null() {
                    return Ok(ReplicaIdentity::Nothing);
                }
                let natts = crate::f2::leaf_fast::natts(crate::f2::leaf_fast::relation_desc(relation));
                let keys: Vec<_> = {
                    let keys = (0..natts).map(|i| bms_is_member(i as i32 + 8, attrs)).collect();
                    bms_free(attrs);
                    keys
                };
                Ok(if keys.iter().any(|&key| key) { ReplicaIdentity::Key(keys) } else { ReplicaIdentity::Nothing })
            }
            _ => Ok(ReplicaIdentity::Nothing),
        }
    }
}
pub(crate) fn put_option(
    fc: &sift_abi::HostCallInfo,
    setting: Option<&core::ffi::CStr>,
    value: &core::ffi::CStr,
    source: Option<&core::ffi::CStr>,
    datum: u64,
) -> Result<(), SiftError> {
    let mut values = [datum, 0, 0, 0];
    let mut nulls = [false, setting.is_none(), false, source.is_none()];
    for (out, text) in values[1..].iter_mut().zip([setting, Some(value), source]) {
        if let Some(text) = text {
            *out = crate::f2::pg::text_datum(text.as_ptr())? as u64;
        }
    }
    crate::f2::pg::put_values(ptr::from_ref(fc).cast_mut(), values.as_mut_ptr().cast(), nulls.as_mut_ptr())
}
pub(crate) fn delete_build(build: crate::f2::pg::ValidationBuild) -> Result<(), SiftError> {
    unsafe {
        let parent = pg_mcxt_parent(build.context);
        let mut held = sift_pg_base::abi::engine::CMemTracker::default();
        let r = sift_rs_r3_mem_init(
            ptr::from_mut(&mut held).cast(),
            c"concurrent validation".as_ptr(),
            parent,
            false,
            1,
            1,
            1,
        );
        if r.is_ok() {
            let _ = sift_mem_used(&mut held);
            sift_mem_end(&mut held);
        }
        let d = mcxt_delete(build.context);
        r.and(d)
    }
}
fn check_attributes(desc: &sift_abi::PgTupleDesc, values: usize, nulls: usize) -> Result<(), SiftError> {
    if crate::f2::leaf_fast::natts(desc) > values.min(nulls) {
        return Err(SiftError::invariant("tuple descriptor exceeds attribute buffers"));
    }
    Ok(())
}
pub fn form_index_tuple<'a>(
    desc: &'a sift_abi::PgTupleDesc,
    values: &mut [u64],
    nulls: &mut [bool],
    tid: CItemPointerData,
    relid: u32,
) -> Result<PgRef<'a, HeapTupleData>, SiftError> {
    check_attributes(desc, values.len(), nulls.len())?;
    let tuple = crate::f2::pg::form_tuple(ptr::from_ref(desc).cast_mut(), values.as_mut_ptr(), nulls.as_mut_ptr())?;
    unsafe {
        wr_at(tuple, pg_layout().heap_self, tid);
        wr_at(tuple, pg_layout().heap_table, relid);
        PgRef::from_raw(tuple).ok_or_else(|| SiftError::invariant("missing formed tuple"))
    }
}
pub fn deform_heap(
    tuple: &HeapTupleData,
    desc: &sift_abi::PgTupleDesc,
    values: &mut [u64],
    nulls: &mut [bool],
) -> Result<(), SiftError> {
    check_attributes(desc, values.len(), nulls.len())?;
    crate::f2::pg::deform_tuple(
        ptr::from_ref(desc).cast_mut(),
        ptr::from_ref(tuple).cast_mut(),
        values.as_mut_ptr(),
        nulls.as_mut_ptr(),
    )
}
pub fn integer_row(fc: &sift_abi::HostCallInfo, vals: &[i64]) -> Result<u64, SiftError> {
    let mut values = [0u64; 8];
    for (dst, &val) in values.iter_mut().zip(vals) {
        *dst = val as u64;
    }
    crate::f2::pg::result_row(ptr::from_ref(fc).cast_mut(), values.as_mut_ptr(), [false; 8].as_mut_ptr())
        .map(|row| row as u64)
}
pub fn hot_unchanged(
    relation: &sift_abi::HostRel,
    attrs: Option<&sift_pg_sys::pg::Bitmapset>,
    old: &HeapTupleData,
    new: &MinimalTupleData,
) -> Result<bool, SiftError> {
    for attr in unsafe { sift_pg_base::pg::ast::bms_iter(attrs.map_or(ptr::null(), ptr::from_ref).cast()) } {
        let number = attr - 7;
        if number <= 0
            || !crate::f2::pg::attr_equal(
                relation.as_ptr(),
                ptr::from_ref(old).cast_mut(),
                ptr::from_ref(new).cast_mut(),
                number as i16,
            )?
        {
            return Ok(false);
        }
    }
    Ok(true)
}
#[derive(Debug, Default)]
pub struct IndexBuild {
    pub estate: *mut sift_abi::PgExecutorState,
    pub context: *mut sift_abi::HostMemCtx,
    pub slot: *mut sift_abi::HostSlot,
    pub snapshot: *mut sift_abi::HostSnap,
    pub attrs: *mut c_void,
    pub temporary: bool,
    pub mvcc: bool,
    pub oldest: u32,
}
pub fn index_build(
    relation: &sift_abi::HostRel,
    info: &sift_abi::PgIndexInfo,
    scan: Option<&TableScanDescData>,
) -> Result<IndexBuild, SiftError> {
    unsafe {
        let tbl = relation.as_ptr();
        let ii = ptr::from_ref(info).cast_mut();
        let base = crate::f2::pg::prepare_executor(tbl, ii)?;
        let mut attrs = crate::f2::pg::index_attrs(ii)?;
        if !attrs.is_null() && bms_is_member(7, attrs.cast()) {
            bms_free(attrs.cast());
            attrs = ptr::null_mut();
        }
        let (sn, temporary) = if let Some(scan) = scan {
            (rd_at::<*mut c_void>(ptr::from_ref(scan), pg_layout().scan_snapshot), false)
        } else if rd_at::<bool>(ii, pg_layout().index_concurrent) {
            let ts = crate::f2::pg::transaction_snapshot()?;
            (crate::f2::pg::register_snapshot(ts)?.cast(), true)
        } else {
            ((&raw const SnapshotAnyData).cast_mut(), false)
        };
        let mvcc = rd_at::<c_int>(sn, pg_layout().snap_type) == pg_layout().snapshot_mvcc;
        let oldest = if sn == (&raw const SnapshotAnyData).cast_mut() { crate::f2::pg::oldest_xid(tbl)? } else { 0 };
        Ok(IndexBuild {
            estate: base.estate,
            context: base.context.cast(),
            slot: base.slot,
            snapshot: sn.cast(),
            attrs: attrs.cast(),
            temporary,
            mvcc,
            oldest,
        })
    }
}
pub fn vacuum_truncate(relation: &sift_abi::HostRel) -> Result<u64, SiftError> {
    unsafe {
        let mut output: u64 = Default::default();
        {
            let relid = u64::from(rd_at::<u32>(relation.as_ptr(), pg_layout().relation_id));
            let res = (|| -> Result<bool, SiftError> {
                let lst = crate::f2::pg::reloptions(relid as u32)?;
                let mut trunc = true;
                let len = if lst.is_null() { 0 } else { rd_at::<c_int>(lst, pg_layout().list_length).max(0) as usize };
                let elems: *const *mut c_void =
                    if len > 0 { rd_at(lst, pg_layout().list_elements) } else { ptr::null() };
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
pub fn sort_keys(relation: &sift_abi::HostRel, keys: &[i16]) -> Result<HeapSort, SiftError> {
    assert!(keys.len() <= 8);
    let desc = crate::f2::leaf_fast::relation_desc(relation);
    let mut ops = [0u32; 8];
    let mut colls = [0u32; 8];
    for (i, &k) in keys.iter().enumerate() {
        if k <= 0 || k as usize > crate::f2::leaf_fast::natts(desc) {
            return Err(SiftError::invariant("sort key outside tuple descriptor"));
        }
        let (typid, coll) = unsafe {
            let at = sys::pg_tupdesc_full_attr(ptr::from_ref(desc).cast_mut().cast(), (k - 1) as usize);
            (sys::pg_att_type(at), sys::pg_att_collation(at))
        };
        ops[i] = crate::f2::pg::less_operator(typid)?;
        colls[i] = coll;
    }
    crate::f2::pg::heap_sort(
        ptr::from_ref(desc).cast_mut(),
        keys.as_ptr().cast_mut(),
        ops.as_mut_ptr(),
        colls.as_mut_ptr(),
        keys.len() as i32,
    )
}
pub fn sort_finish(
    relation: &sift_abi::HostRel,
    scan: PgRef<'_, TableScanDescData>,
    mut state: HeapSort,
) -> Result<HeapSort, SiftError> {
    crate::f2::pg::finish_scan(scan.as_ptr(), state.sort)?;
    crate::f2::pg::drop_slot(state.slot)?;
    let desc = crate::f2::leaf_fast::relation_desc(relation);
    state.slot = crate::f2::pg::minimal_slot(ptr::from_ref(desc).cast_mut())?;
    Ok(state)
}
pub fn next_row(scan: &TableScanDescData, slot: &sift_abi::HostSlot) -> Result<Option<u64>, SiftError> {
    let slot = slot.as_ptr();
    if !crate::f2::pg::next_slot(ptr::from_ref(scan).cast_mut(), slot)? {
        return Ok(None);
    }
    Ok(Some(unsafe { sift_key_from_tid(&*slot.cast::<u8>().add(pg_layout().slot_tid).cast()) }))
}
pub fn broken_chain(info: &mut sift_abi::PgIndexInfo) {
    unsafe { wr_at::<bool>(ptr::from_mut(info), pg_layout().index_broken, true) };
}
pub fn drop_sort(state: HeapSort) -> Result<(), SiftError> {
    crate::f2::pg::drop_slot(state.slot).and(crate::f2::pg::end_sort(core::ptr::NonNull::new(state.sort)))
}
pub fn put_root(state: &RootSort, root: u64, own: u64) -> Result<(), SiftError> {
    let put = state.input;
    crate::f2::pg::clear_slot(put)?;
    unsafe {
        let vals: *mut [u64; 2] = rd_at(put, pg_layout().slot_values);
        let nulls: *mut [bool; 2] = rd_at(put, pg_layout().slot_isnull);
        vals.write([root, own]);
        nulls.write([false; 2]);
    }
    crate::f2::pg::store_virtual(put)?;
    crate::f2::pg::put_slot(state.sort, put, ptr::null_mut())
}
pub fn drop_roots(state: RootSort) -> Result<(), SiftError> {
    crate::f2::pg::drop_slot(state.input)
        .and(crate::f2::pg::drop_slot(state.output))
        .and(crate::f2::pg::end_sort(core::ptr::NonNull::new(state.sort)))
}
pub fn has_triggers(relation: &sift_abi::HostRel) -> Result<u64, SiftError> {
    unsafe { Ok(u64::from(!rd_at::<*mut c_void>(relation.as_ptr(), pg_layout().relation_triggers).is_null())) }
}
pub fn load_restrictions(relation: &sift_abi::HostRel, parallel: bool) -> Result<u64, SiftError> {
    unsafe {
        let rel = relation.as_ptr();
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
                let adbin: *mut c_void = rd_at(defval.add(i * pg_layout().size_attrdefault), pg_layout().default_expr);
                if crate::f2::pg::calls_function(adbin.cast(), par)? {
                    return Ok(1);
                }
            }
            let nchk = rd_at::<u16>(constr, pg_layout().constr_ncheck) as usize;
            let chk: *const u8 = rd_at(constr, pg_layout().constr_checks);
            for i in 0..nchk {
                let ccbin: *mut c_void = rd_at(chk.add(i * pg_layout().size_constrcheck), pg_layout().check_expr);
                if crate::f2::pg::calls_function(ccbin.cast(), par)? {
                    return Ok(1);
                }
            }
        }
        let ixs = crate::f2::pg::index_list(rel.cast())?;
        for oid in sift_pg_base::pg::ast::list_iter_oid(ixs.cast()) {
            let code = crate::f2::pg::index_restrictions(oid, par)?;
            if code != 0 {
                return Ok(code as u64);
            }
        }
        Ok(0)
    }
}
