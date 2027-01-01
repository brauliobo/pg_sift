use crate::common::{TABLE_ERR_EVENT_TRIGGER_PROTOCOL, TABLE_ERR_UNDEFINED_TABLE, cstr_str, pg_alloc_in, raise_pg_err};
use crate::host::sift_mem_budget_bytes;
use crate::host::{emit_pg_msg, isolation_uses_xact_snapshot};
use crate::host::{sift_maint_busy, sift_rel_label};
use crate::host::{sift_subxact_callback, sift_xact_callback, sift_xact_touch};
use crate::host::{sift_vacuum_rewrite_budget, sift_vacuum_rewrite_cap};
use crate::types::{rd_at, wr_at};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;
use sift_pg_base::pg::externs::{CacheMemoryContext, GetCurrentSubTransactionId, IsInParallelMode, bms_is_member};
pub use sift_pg_base::pg::server::ActiveSnapshotSet;
use sift_pg_base::sys::{self, pg_layout};
use sift_pg_sys::pg::{GetOuterUserId, SetCurrentStatementStartTimestamp};
const MOVED_PARTITIONS_BLK: u32 = 0xFFFF_FFFF;
const MOVED_PARTITIONS_OFF: u16 = 0xFFFD;
const MOVED_PARTITIONS_KEY: u64 = ((MOVED_PARTITIONS_BLK as u64) << 16) | (MOVED_PARTITIONS_OFF as u64);
use core::sync::atomic::{AtomicBool, Ordering};
use sift_pg_base::abi::consts::{PG_NOTICE, SIFT_BUDGET_MAINT_MEM, SIFT_PAGE_DATA_OFFSET};
use sift_pg_base::abi::consts_shared::PG_LOG;
use sift_pg_base::pg::RelFields;
static SIFT_TBL_LOAD_FROM_COPY: AtomicBool = AtomicBool::new(false);
pub static SIFT_TBL_COALESCE: AtomicBool = AtomicBool::new(false);
use sift_pg_base::pg::externs::sift_dead_rewrite_pct;
unsafe extern "C" {
    static IsBinaryUpgrade: bool;
    static IsUnderPostmaster: bool;
    static max_parallel_maintenance_workers: c_int;
    static sift_async_maintenance: bool;
    static mut sift_vacuum_parallel_workers: c_int;
    static sift_tbl_max_segments: c_int;
    static sift_tbl_write_buffer_limit: c_int;
    static sift_tbl_wide_rows: bool;
    static sift_tbl_inline_promote: bool;
    static sift_tbl_async_promote: bool;
    static sift_tbl_backpressure: c_int;
    static sift_tbl_hot_update: bool;
    static sift_tbl_bulk_groups: bool;
    static sift_col_table_lookup: bool;
    static sift_col_table_key_table: bool;
    static sift_tbl_compression_spec: *const c_char;
    static sift_tbl_dead_rewrite_pct: c_int;
    static sift_tbl_auto_defrag: bool;
    static sift_tbl_auto_defrag_free_pct: c_int;
    static sift_tbl_auto_defrag_budget: c_int;
    static sift_tbl_auto_defrag_coalesce: bool;
    static sift_tbl_auto_defrag_indexes: bool;
    #[cfg(feature = "testing")]
    static sift_test_bitmap_no_visible: bool;
    #[cfg(feature = "testing")]
    static sift_test_bitmap_bulk_rows: c_int;
    #[cfg(feature = "testing")]
    static sift_test_vacuum_batch_bytes: c_int;
}
use sift_pg_base::pg::externs::{GetCurrentTimestamp, RecoveryInProgress};
#[inline]
pub(crate) fn f1_default_bool(idx: usize) -> bool {
    unsafe {
        match idx {
            1 => sift_tbl_wide_rows,
            2 => sift_tbl_inline_promote,
            3 => sift_tbl_async_promote,
            5 => sift_tbl_hot_update,
            6 => sift_tbl_bulk_groups,
            7 => sift_col_table_lookup,
            8 => sift_col_table_key_table,
            11 => sift_tbl_auto_defrag,
            14 => sift_tbl_auto_defrag_coalesce,
            15 => sift_tbl_auto_defrag_indexes,
            _ => false,
        }
    }
}
pub(crate) fn f1_default_i32(idx: usize) -> i32 {
    unsafe {
        match idx {
            0 => sift_tbl_write_buffer_limit,
            4 => sift_tbl_backpressure,
            10 => sift_tbl_dead_rewrite_pct,
            12 => sift_tbl_auto_defrag_free_pct,
            13 => sift_tbl_auto_defrag_budget,
            _ => 0,
        }
    }
}

pub(crate) fn f1_default_text(idx: usize) -> std::borrow::Cow<'static, core::ffi::CStr> {
    let compression = unsafe { sift_tbl_compression_spec };
    if idx == 9 && !compression.is_null() {
        std::borrow::Cow::Owned(unsafe { core::ffi::CStr::from_ptr(compression) }.to_owned())
    } else {
        std::borrow::Cow::Borrowed(c"")
    }
}
pub(crate) fn f2_defaults() -> (i32, bool) {
    unsafe { (sift_dead_rewrite_pct, sift_async_maintenance) }
}
pub(crate) fn is_binary_upgrade() -> bool {
    unsafe { IsBinaryUpgrade }
}
pub(crate) fn vacuum_workers() -> i32 {
    unsafe { sift_vacuum_parallel_workers }
}
pub(crate) fn set_vacuum_workers(count: i32) {
    unsafe { sift_vacuum_parallel_workers = count }
}
pub fn max_segments() -> i32 {
    unsafe { sift_tbl_max_segments }
}
pub fn load_from_copy() -> bool {
    SIFT_TBL_LOAD_FROM_COPY.load(Ordering::Relaxed)
}
pub fn set_load_from_copy(value: bool) {
    SIFT_TBL_LOAD_FROM_COPY.store(value, Ordering::Relaxed)
}
pub fn set_coalesce(value: bool) {
    SIFT_TBL_COALESCE.store(value, Ordering::Relaxed)
}
pub fn bitmap_settings() -> (bool, u32) {
    #[cfg(feature = "testing")]
    unsafe {
        (sift_test_bitmap_no_visible, sift_test_bitmap_bulk_rows as u32)
    }
    #[cfg(not(feature = "testing"))]
    (false, 50)
}
pub fn load_workers(rel: &sift_abi::HostRel) -> (bool, i32) {
    unsafe {
        let n = max_parallel_maintenance_workers;
        (IsUnderPostmaster && !IsInParallelMode() && ActiveSnapshotSet() && !rel.is_temporary() && n > 0, n & 0x7fff)
    }
}
pub fn vacuum_batch_bytes() -> u64 {
    #[cfg(feature = "testing")]
    unsafe {
        if sift_test_vacuum_batch_bytes > 0 {
            return sift_test_vacuum_batch_bytes as u64;
        }
    }
    (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 2) as u64
}
pub fn async_maintenance() -> bool {
    unsafe { sift_async_maintenance && IsUnderPostmaster && !RecoveryInProgress() }
}
pub fn relation_cname(relation: &sift_abi::HostRel) -> &core::ffi::CStr {
    unsafe {
        let class = (*relation.as_ptr().cast::<sift_pg_sys::pg::RelationData>()).rd_rel;
        core::ffi::CStr::from_ptr((*class).relname.data.as_ptr())
    }
}
pub(crate) fn relation_namespace(relation: &sift_abi::HostRel) -> u32 {
    unsafe {
        let class = (*relation.as_ptr().cast::<sift_pg_sys::pg::RelationData>()).rd_rel;
        (*class).relnamespace.into()
    }
}
fn parse_bool_pg(s: &str) -> Option<bool> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let lo = t.to_ascii_lowercase();
    for &y in &["true", "on", "yes", "1"] {
        if y.starts_with(&lo) {
            return Some(true);
        }
    }
    for &n in &["false", "off", "no", "0"] {
        if n.starts_with(&lo) {
            return Some(false);
        }
    }
    None
}
pub unsafe fn external_attr(index: usize, desc: &sift_abi::PgTupleDesc, datum: u64) -> bool {
    unsafe {
        let att_p = sys::pg_tupdesc_full_attr(desc.as_ptr().cast(), index);
        let attlen: i16 = sys::pg_att_len(att_p);
        let p = core::ptr::with_exposed_provenance::<u8>(datum as usize);
        attlen == -1 && !p.is_null() && *p == 0x01
    }
}
pub fn ignored_option(relation: &sift_abi::HostRel, input_option: &core::ffi::CStr) -> Result<(), SiftError> {
    let opt = input_option.to_string_lossy();
    let rname = relation_name(relation);
    emit_pg_msg(
        PG_NOTICE as i64,
        &format!("option \"{opt}\" of sift_table \"{rname}\" is an option of Format 1 that Format 2.0 ignores"),
        None,
        Some("It is kept so that scripts written for pg_sift 5.1 run; take it out of them."),
    )
}
pub fn log_option(name: &core::ffi::CStr, value: &core::ffi::CStr, relid: u64) -> Result<(), SiftError> {
    let k = name.to_string_lossy();
    let v = value.to_string_lossy();
    let lbl = unsafe { cstr_str(sift_rel_label(relid as u32)) };
    emit_pg_msg(
        PG_LOG as i64,
        &format!("ignoring the option \"{k}\" = \"{v}\" of table {lbl} in sift.table_option_values"),
        None,
        None,
    )
}
pub fn missing_options() -> Result<(), SiftError> {
    Err(raise_pg_err(
        TABLE_ERR_UNDEFINED_TABLE,
        "sift.table_option_values does not exist",
        None,
        Some("Run ALTER EXTENSION pg_sift UPDATE."),
    ))
}
pub use sift_table_f2::f2_leaf_fast_abi_types::{
    DeleteItemMeta, Locator, MarkDeleted, ParseBool, ParseFloat, TableCache,
};
pub fn parse_bool(input: &core::ffi::CStr) -> Result<ParseBool, SiftError> {
    let mut output: ParseBool = Default::default();
    if let Ok(s) = input.to_str()
        && let Some(b) = parse_bool_pg(s)
    {
        output.value = u64::from(b);
        output.valid = 1;
    } else {
        output.valid = 0;
    }
    Ok(output)
}
pub fn parse_float(input: &core::ffi::CStr) -> Result<ParseFloat, SiftError> {
    let mut output: ParseFloat = Default::default();
    if let Ok(s) = input.to_str()
        && let Ok(d) = s.trim().parse::<f64>()
        && d.is_finite()
    {
        output.bits = d.to_bits();
        output.valid = 1;
        return Ok(output);
    }
    output.valid = 0;
    Ok(output)
}
#[derive(Debug, Default)]
pub struct TblAttribute {
    pub number: i64,
    pub attr: *mut c_void,
    pub typid: u64,
    pub usable: u64,
    pub property: u64,
}
pub fn attribute(
    input_number: i64,
    relation: &sift_abi::HostRel,
    name: Option<&core::ffi::CStr>,
) -> Result<TblAttribute, SiftError> {
    unsafe {
        let mut output: TblAttribute = Default::default();
        let rel = relation.as_ptr();
        let d: *const c_void = rd_at(rel, pg_layout().relation_desc);
        let relid = u64::from(rd_at::<u32>(rel, pg_layout().relation_id));
        let by_name = name.is_some();
        let att = if let Some(nm) = name {
            match crate::f2::pg::attnum(nm.as_ptr(), relid as u32).map(|value| value as u64) {
                Ok(v) => v as i16,
                Err(e) => return Err(e),
            }
        } else {
            input_number as i16
        };
        if att > 0 {
            let fa = sys::pg_tupdesc_full_attr(d.cast(), (att - 1) as usize);
            let dropped = sys::pg_att_isdropped(fa);
            let gen_ch = rd_at::<u8>(fa, pg_layout().att_generated);
            let virt = gen_ch == b'v';
            let byval = sys::pg_att_byval(fa);
            let typid = sys::pg_att_type(fa);
            output.number = i64::from(att);
            output.attr = fa as *mut _;
            output.usable = u64::from(!dropped && !virt);
            output.property = u64::from(if by_name { virt } else { byval });
            output.typid = u64::from(typid);
        } else {
            output.number = i64::from(att);
            output.attr = ptr::null_mut();
            output.usable = 0;
            output.property = 0;
            output.typid = 0;
        }
        Ok(output)
    }
}
pub fn locator(relation: &sift_abi::HostRel) -> Result<Locator, SiftError> {
    unsafe {
        let mut output: Locator = Default::default();
        let rel = relation.as_ptr();
        output.tablespace = u64::from(rd_at::<u32>(rel, pg_layout().relation_spc));
        output.database = u64::from(rd_at::<u32>(rel, pg_layout().relation_db));
        output.number = u64::from(rd_at::<u32>(rel, pg_layout().relation_number));
        Ok(output)
    }
}
pub unsafe fn delete_item_meta(
    index: usize,
    state: &sift_abi::handles::TmIndexDeleteOp,
) -> Result<DeleteItemMeta, SiftError> {
    unsafe {
        let deltids: *const u8 = rd_at(state, pg_layout().del_tids);
        let d_p = deltids.add(index * pg_layout().size_tm_indexdelete);
        let tid = rd_at::<CItemPointerData>(d_p, pg_layout().del_tid);
        let id = rd_at::<u16>(d_p, pg_layout().del_id) as usize;
        let status: *const u8 = rd_at(state, pg_layout().del_status);
        let st_p = status.add(id * pg_layout().size_tm_indexstatus);
        Ok(DeleteItemMeta {
            tid: ((u64::from(tid.block())) << 16) | u64::from(tid.ip_posid),
            known: rd_at::<bool>(st_p, pg_layout().status_known),
            freespace: i32::from(rd_at::<u16>(st_p, pg_layout().status_space)),
        })
    }
}
pub unsafe fn mark_deleted(
    index: usize,
    state: &mut sift_abi::handles::TmIndexDeleteOp,
    dead: u64,
    input_xmax: u64,
    current: u64,
) -> Result<MarkDeleted, SiftError> {
    unsafe {
        let mut output: MarkDeleted = Default::default();
        let ds = ptr::from_mut(state);
        let deltids: *const u8 = rd_at(ds, pg_layout().del_tids);
        let id = rd_at::<u16>(deltids.add(index * pg_layout().size_tm_indexdelete), pg_layout().del_id) as usize;
        let status: *mut u8 = rd_at(ds, pg_layout().del_status);
        let kd_p = status.add(id * pg_layout().size_tm_indexstatus + pg_layout().status_known);
        let kd = (*kd_p != 0) || (dead != 0);
        *kd_p = u8::from(kd);
        let (xmax, cur) = (input_xmax as u32, current as u32);
        output.known = u64::from(kd);
        output.newer = u64::from(cur == 0 || sift_abi::xid::xid_follows(xmax, cur));
        Ok(output)
    }
}
pub unsafe fn set_delete_count(count: i32, state: &mut sift_abi::handles::TmIndexDeleteOp) {
    unsafe { wr_at::<c_int>(ptr::from_mut(state), pg_layout().del_count, count) };
}
#[derive(Debug, Default)]
pub struct PageMeta {
    pub is_new: u64,
    pub kind: u64,
    pub generation: u64,
    pub used: u64,
}
pub fn page_meta(page: &[u8; BLCKSZ]) -> Result<PageMeta, SiftError> {
    unsafe {
        let mut output: PageMeta = Default::default();
        let pg = page.as_ptr();
        let pd_upper: u16 = rd_at(pg, pg_layout().page_upper);
        let is_new = pd_upper == 0;
        if !is_new {
            let pd_lower: u16 = rd_at(pg, pg_layout().page_lower);
            output.kind = u64::from(rd_at::<u16>(pg, BLCKSZ - 16));
            output.generation = rd_at::<u64>(pg, BLCKSZ - 8);
            output.used = u64::from(pd_lower.saturating_sub(SIFT_PAGE_DATA_OFFSET as u16));
        }
        output.is_new = u64::from(is_new);
        Ok(output)
    }
}
pub fn set_page_used(page: &mut [u8; BLCKSZ], used: u64) -> Result<(), SiftError> {
    unsafe {
        wr_at::<u16>(page.as_mut_ptr(), pg_layout().page_lower, (SIFT_PAGE_DATA_OFFSET as u16) + (used as u16));
        Ok(())
    }
}
pub fn page_space(page: &[u8; BLCKSZ]) -> Result<u64, SiftError> {
    unsafe {
        let pd_lower: u16 = rd_at(page.as_ptr(), pg_layout().page_lower);
        let used = u32::from(pd_lower.saturating_sub(SIFT_PAGE_DATA_OFFSET as u16));
        Ok(u64::from((SIFT_PAGE_PAYLOAD as u32).saturating_sub(used)))
    }
}
pub fn statement_start() -> Result<(), SiftError> {
    unsafe {
        SetCurrentStatementStartTimestamp();
        Ok(())
    }
}
pub use sift_pg_base::pg::check_interrupts;
pub fn timestamp() -> Result<u64, SiftError> {
    Ok(GetCurrentTimestamp() as u64)
}
pub fn subtransaction() -> Result<u64, SiftError> {
    Ok(u64::from(GetCurrentSubTransactionId()))
}
pub fn register_callbacks(
    register: bool,
    xact: unsafe extern "C" fn(c_int, *mut c_void),
    subxact: unsafe extern "C" fn(c_int, u32, u32, *mut c_void),
) -> Result<(), SiftError> {
    sift_xact_touch();
    if register {
        sift_xact_callback(Some(xact), ptr::null_mut());
        sift_subxact_callback(Some(subxact), ptr::null_mut());
    }
    Ok(())
}
pub fn maint_busy(worker: i64) -> Result<u64, SiftError> {
    Ok(u64::from(sift_maint_busy(worker as i32)))
}
pub fn rewrite_budget(requested: u64) -> Result<u64, SiftError> {
    Ok(sift_vacuum_rewrite_budget(requested != 0))
}
pub fn rewrite_cap() -> Result<u64, SiftError> {
    Ok(sift_vacuum_rewrite_cap())
}
#[derive(Debug, Default)]
pub struct TupleAttr {
    pub name: *mut core::ffi::c_char,
    pub attr: *mut c_void,
    pub natts: u64,
    pub dropped: u64,
    pub typid: u64,
    pub length: u64,
    pub byval: u64,
}
pub fn tuple_attr(number: i64, desc: &sift_abi::PgTupleDesc) -> Result<TupleAttr, SiftError> {
    unsafe {
        let mut output: TupleAttr = Default::default();
        let d = desc.as_ptr();
        let natts = sys::pg_tupdesc_natts(d.cast());
        if !(1..=i64::from(natts)).contains(&number) {
            return Err(SiftError::invalid("attribute outside tuple descriptor"));
        }
        let att = sys::pg_tupdesc_full_attr(d.cast(), (number - 1) as usize);
        let dropped = sys::pg_att_isdropped(att);
        let typid = sys::pg_att_type(att);
        output.dropped = u64::from(dropped);
        output.typid = u64::from(typid);
        output.length = i64::from(sys::pg_att_len(att)) as u64;
        output.byval = u64::from(sys::pg_att_byval(att));
        output.name = att.byte_add(pg_layout().att_name) as *mut _;
        output.attr = att as *mut _;
        output.natts = u64::from(natts as u32);
        Ok(output)
    }
}
pub fn relation_name(relation: &sift_abi::HostRel) -> &str {
    relation_cname(relation).to_str().unwrap_or_default()
}
pub fn relation_desc(relation: &sift_abi::HostRel) -> &sift_abi::PgTupleDesc {
    unsafe { &*rd_at::<*mut sift_abi::PgTupleDesc>(relation.as_ptr(), pg_layout().relation_desc) }
}
pub fn natts(desc: &sift_abi::PgTupleDesc) -> usize {
    unsafe { sys::pg_tupdesc_natts(desc.as_ptr().cast()) as usize }
}
pub fn attr_member(number: usize, attrs: &sift_pg_sys::pg::Bitmapset) -> bool {
    unsafe { bms_is_member(number as i32 + 7, ptr::from_ref(attrs).cast()) }
}
pub fn outer_user() -> Result<u64, SiftError> {
    unsafe { Ok(u64::from(GetOuterUserId())) }
}
#[derive(Debug, Default)]
pub struct DdlEvent {
    pub statement: *mut c_void,
    pub relation: *mut sift_abi::HostRel,
    pub commands: *mut c_void,
    pub kind: u64,
    pub at_end: u64,
}
pub fn ddl_event(fc: &sift_abi::HostCallInfo) -> Result<DdlEvent, SiftError> {
    unsafe {
        let mut output: DdlEvent = Default::default();
        let ev = crate::f2::pg::event_trigger(fc)?;
        if !ev.ok {
            return Err(raise_pg_err(
                TABLE_ERR_EVENT_TRIGGER_PROTOCOL,
                "not fired by the event trigger manager",
                None,
                None,
            ));
        }
        let st = ev.tree;
        output.statement = st;
        output.at_end = u64::from(cstr_str(ev.event.cast()) == "ddl_command_end");
        let ntag: c_int = rd_at(st, pg_layout().node_tag);
        if ntag == pg_layout().t_altertablestmt {
            output.relation = rd_at(st, pg_layout().alter_relation);
            output.commands = rd_at(st, pg_layout().alter_cmds);
            output.kind = 1;
        } else if ntag == pg_layout().t_renamestmt
            && rd_at::<c_int>(st, pg_layout().rename_type) == pg_layout().object_column
        {
            output.relation = rd_at(st, pg_layout().rename_relation);
            output.kind = 2;
        } else if ntag == pg_layout().t_createtrigstmt {
            output.relation = rd_at(st, pg_layout().trigger_relation);
            let fnm: *const c_void = rd_at(st, pg_layout().trigger_func);
            let len = if fnm.is_null() { 0 } else { rd_at::<c_int>(fnm, pg_layout().list_length) };
            let mut rep = false;
            if len > 0 {
                let elems: *const *const c_void = rd_at(fnm, pg_layout().list_elements);
                let last = *elems.add((len - 1) as usize);
                let sval: *const c_char = rd_at(last, pg_layout().string_value);
                rep = !sval.is_null() && cstr_str(sval) == "repack_trigger";
            }
            output.kind = if rep { 3 } else { 0 };
        } else {
            output.kind = 0;
        }
        Ok(output)
    }
}
#[derive(Debug, Default)]
pub struct DdlCommand {
    pub partition: *mut c_void,
    pub kind: u64,
}
pub unsafe fn ddl_command(command: &sift_abi::PgNode) -> DdlCommand {
    let command = ptr::from_ref(command);
    unsafe {
        let mut output: DdlCommand = Default::default();
        let st: c_int = rd_at(command, pg_layout().cmd_type);
        output.kind = if st == pg_layout().at_addcolumn || st == pg_layout().at_altercolumntype {
            1
        } else if st == pg_layout().at_attachpartition
            || st == pg_layout().at_detachpartition
            || st == pg_layout().at_detachpartitionfinalize
        {
            let def: *const c_void = rd_at(command, pg_layout().cmd_def);
            output.partition = rd_at(def, pg_layout().partition_name);
            2
        } else if st == pg_layout().at_addinherit || st == pg_layout().at_dropinherit {
            3
        } else {
            0
        };
        output
    }
}
pub fn table_cache(relation: &sift_abi::HostRel) -> Result<TableCache, SiftError> {
    unsafe {
        let mut output: TableCache = Default::default();
        let r = relation.as_ptr();
        crate::f2::pg::require_table(r)?;
        let ops = crate::f2::pg::format_ops(r)?.cast_const();
        let f1_ops = &raw const crate::am::router::sift_tbl_f1_ops;
        if ops != f1_ops {
            output.id = u64::from((*ops).format_major);
            output.is_f1 = 0;
            return Ok(output);
        }
        output.id = u64::from(rd_at::<u32>(r, pg_layout().relation_id));
        output.number = u64::from(rd_at::<u32>(r, pg_layout().relation_number));
        let has_c = !rd_at::<*mut c_void>(r, pg_layout().relation_cache).is_null();
        output.cached = u64::from(has_c);
        if !has_c {
            let hdr = match pg_alloc_in(CacheMemoryContext, 8, false) {
                Ok(p) => p,
                Err(e) => return Err(e),
            };
            wr_at(hdr, 0, f1_ops);
            wr_at(r, pg_layout().relation_cache, hdr);
        }
        output.is_f1 = 1;
        Ok(output)
    }
}
pub fn moved_key() -> Result<u64, SiftError> {
    Ok(MOVED_PARTITIONS_KEY)
}
pub fn follow_update(
    failure: &mut sift_pg_sys::pg::TM_FailureData,
    tid: &mut CItemPointerData,
) -> Result<i64, SiftError> {
    let ctid = CItemPointerData {
        bi_hi: failure.ctid.ip_blkid.bi_hi,
        bi_lo: failure.ctid.ip_blkid.bi_lo,
        ip_posid: failure.ctid.ip_posid,
    };
    if ctid.block() == MOVED_PARTITIONS_BLK && ctid.ip_posid == MOVED_PARTITIONS_OFF {
        Ok(1)
    } else if unsafe { isolation_uses_xact_snapshot() } {
        Ok(2)
    } else {
        *tid = ctid;
        failure.traversed = true;
        Ok(0)
    }
}
