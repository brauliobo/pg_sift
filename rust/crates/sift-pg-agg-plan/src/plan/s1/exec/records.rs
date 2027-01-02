use crate::pg::NodeOpt;
use crate::plan::host::exec::leaf::lazy::LazyScan;
use crate::plan::order::osa::RsAggMode;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_exec::generic::eval::CAggGenAggHead;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_sys::pg::*;

#[repr(C)]
struct PerTransition {
    aggref: *mut Aggref,
    shared: bool,
    sort_required: bool,
    inputs: i32,
    trans_inputs: i32,
    trans_oid: Oid,
    serial_oid: Oid,
    deserial_oid: Oid,
    trans_type: Oid,
    trans: FmgrInfo,
    serial: FmgrInfo,
    deserial: FmgrInfo,
    collation: Oid,
    sort_cols: i32,
    distinct_cols: i32,
    sort_idx: *mut AttrNumber,
    sort_ops: *mut Oid,
    sort_collations: *mut Oid,
    nulls_first: *mut bool,
    equal_one: FmgrInfo,
    equal_multi: *mut ExprState,
    initial: Datum,
    initial_null: bool,
    input_len: i16,
    trans_len: i16,
    input_byval: bool,
    trans_byval: bool,
    sort_slot: *mut TupleTableSlot,
    unique_slot: *mut TupleTableSlot,
    sort_desc: TupleDesc,
    last: Datum,
    last_null: bool,
    has_last: bool,
    sort_states: *mut *mut Tuplesortstate,
    trans_call: FunctionCallInfo,
    serial_call: FunctionCallInfo,
    deserial_call: FunctionCallInfo,
}

#[repr(C)]
struct PerAggregate {
    aggref: *mut Aggref,
    transno: i32,
    final_oid: Oid,
    final_fn: FmgrInfo,
    final_args: i32,
    direct_args: *mut List,
    result_len: i16,
    result_byval: bool,
    shareable: bool,
}

#[repr(C)]
pub(crate) struct GenAgg {
    pub head: CAggGenAggHead,
    pertrans: PerTransition,
    peragg: PerAggregate,
    transfn: FmgrInfo,
    finalfn: FmgrInfo,
    combinefn: FmgrInfo,
    tfc: FunctionCallInfo,
    ffc: FunctionCallInfo,
    cfc: FunctionCallInfo,
    serialfn: FmgrInfo,
    deserialfn: FmgrInfo,
    sfc: FunctionCallInfo,
    dfc: FunctionCallInfo,
    pub strict: bool,
    has_final: bool,
    pub has_combine: bool,
    nfinal: i32,
    ndirect: i32,
    pub transtype: Oid,
    tlen: i16,
    tbyval: bool,
    pub rlen: i16,
    pub rbyval: bool,
    pub initval: Datum,
    pub initnull: bool,
    dir: *mut Datum,
    dirnull: *mut bool,
    sort: *mut PgNode,
    mode: *mut RsAggMode,
    pub nsid: u32,
    held: *mut PgNode,
}

impl GenAgg {
    pub(crate) fn sort_node(&self) -> NodeOpt<'_> {
        super::super::opt_nodes!(self.sort)[0]
    }
    pub(crate) fn set_aggrefs(&mut self, aggref: NodeOpt<'_>) {
        self.pertrans.aggref = aggref.as_ptr().cast();
        self.peragg.aggref = aggref.as_ptr().cast();
    }
    pub(crate) fn transfn_offset() -> usize {
        core::mem::offset_of!(GenAgg, transfn)
    }
    pub(super) fn mode_addr(&self) -> u64 {
        self.mode as u64
    }
    pub(super) fn sort_addr(&self) -> u64 {
        self.sort as u64
    }
    pub(super) fn set_sort(&mut self, sort: NodeOpt<'_>) {
        self.sort = sort.as_ptr();
    }
    pub(super) fn clear_mode_and_sort(
        &mut self,
    ) -> core::result::Result<Option<sift_pg_base::pg::PgOwned<'_, RsAggMode>>, SiftError> {
        let mode = self.mode;
        self.sort = core::ptr::null_mut();
        self.mode = core::ptr::null_mut();
        if mode.is_null() {
            return Ok(None);
        }
        // SAFETY: `mode` was stored by `open_mode_table` from `agg_mode_new`.
        Ok(Some(unsafe { sift_pg_base::pg::PgOwned::from_opaque(mode.cast())? }))
    }
    pub(super) fn set_mode(&mut self, mode: Option<sift_pg_base::pg::PgOwned<'_, RsAggMode>>) {
        self.mode = mode.map_or(core::ptr::null_mut(), |m| m.as_opaque().cast());
    }
    pub(super) fn set_direct(&mut self, index: usize, value: u64, is_null: bool) {
        unsafe {
            sift_pg_base::guard::opt_slice_mut(self.dir, index + 1)[index] = value as _;
            sift_pg_base::guard::opt_slice_mut(self.dirnull, index + 1)[index] = is_null;
        }
    }
}

pub(super) fn gen_agg<'a>(node: NodeOpt<'a>) -> core::result::Result<&'a mut GenAgg, SiftError> {
    let ptr = node.ok_or_else(|| SiftError::invariant("missing generic aggregate"))?.as_ptr();
    Ok(unsafe { &mut *ptr.cast::<GenAgg>() })
}

pub(super) fn lazy_scan<'a>(node: NodeOpt<'a>) -> core::result::Result<&'a mut LazyScan, SiftError> {
    let ptr = node.ok_or_else(|| SiftError::invariant("missing lazy scan"))?.as_ptr();
    Ok(unsafe { &mut *ptr.cast::<LazyScan>() })
}

#[repr(C)]
struct IndexKeys {
    scan_keys: ScanKey,
    num_scan_keys: i32,
    order_keys: ScanKey,
    num_order_keys: i32,
    runtime_keys: *mut IndexRuntimeKeyInfo,
    num_runtime_keys: i32,
    ready: bool,
    context: *mut ExprContext,
    relation: Relation,
}

#[repr(C)]
struct ScanKeyRelPrefix {
    scan: ScanState,
    qual: *mut ExprState,
    order: *mut List,
    keys: IndexKeys,
}

#[repr(C)]
struct IndexOnlyPrefix {
    scan: ScanState,
    recheck: *mut ExprState,
    keys: IndexKeys,
}

#[repr(C)]
struct BitmapPrefix {
    scan: ScanState,
    result: *mut TIDBitmap,
    scan_keys: ScanKey,
    num_scan_keys: i32,
    runtime_keys: *mut IndexRuntimeKeyInfo,
    num_runtime_keys: i32,
    array_keys: *mut IndexArrayKeyInfo,
    num_array_keys: i32,
    ready: bool,
    context: *mut ExprContext,
    relation: Relation,
}

pub(crate) fn index_relation_node<'pg>(state: crate::pg::NodeOpt<'pg>) -> crate::pg::NodeOpt<'pg> {
    let ptr = state?.as_ptr();
    unsafe {
        let rel = match crate::plan::host::client::node_tags(ptr, false).2 {
            36 => (*ptr.cast::<ScanKeyRelPrefix>()).keys.relation,
            37 => (*ptr.cast::<IndexOnlyPrefix>()).keys.relation,
            38 => (*ptr.cast::<BitmapPrefix>()).relation,
            _ => core::ptr::null_mut(),
        };
        sift_pg_base::pg::borrow::PgRef::from_raw(rel.cast())
    }
}
pub(crate) fn index_relation(state: crate::pg::NodeOpt<'_>) -> u64 {
    index_relation_node(state).as_ptr() as u64
}
const _: () = {
    use core::mem::offset_of;
    assert!(offset_of!(GenAgg, strict) == 952);
    assert!(offset_of!(GenAgg, nsid) == 1024);
    assert!(offset_of!(IndexOnlyPrefix, keys.relation) == size_of::<ScanState>() + 64);
    assert!(offset_of!(ScanKeyRelPrefix, keys.relation) == size_of::<ScanState>() + 72);
    assert!(offset_of!(BitmapPrefix, relation) == size_of::<ScanState>() + 64);
};
