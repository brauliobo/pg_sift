use crate::leaf::scan_callbacks::{sift_f2_pull_begin, sift_f2_pull_end, sift_f2_pull_next};
use crate::preagg::core::abi::{CPartBind, CSiftAggPreagg};
use crate::preagg::core::host::sift_derived_kind;
use crate::scan::fill::abi::CAggCol;
use crate::stats::card_mstats::card::{sift_f2_card_build_full, sift_f2_card_view_size};
use crate::stats::card_mstats::card_abi::{CCardRel, CF2CardView};
use crate::stats::card_mstats::sift_f2_card_ensure_col;
use crate::stats::card_shm::CCardShmKey;
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering};
use sift_abi::pg::{BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT8OID};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::abi::inline::{group_acc_op, sift_agg_acc_combine, sift_agg_nan_op, sift_card_col};
use sift_pg_agg_exec::abi::vec::{CSiftBatchSel, CSiftVec, SVEC_I64};
use sift_pg_agg_exec::group::abi::CSiftAggGroup;
use sift_pg_agg_exec::scan::vet::CSiftAggVet;
use sift_pg_agg_exec::win::datebin::sift_datebin_batch;
use sift_pg_agg_exec::win::tseries::CSiftDateBin;
use sift_pg_agg_plan::plan::pb::exports::card::sift_agg_card_leaf;
use sift_pg_agg_plan::plan::pb::exports::join::sift_datebin_raise;
use sift_pg_base::abi::agg_types::CSiftAggSpec;
use sift_pg_base::abi::sift_types::SiftPlanPartList;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::preagg::api::am::sift_preagg_family_meta_read;
use sift_pg_f2_scope::preagg::api::synopsis_kll::{
    sift_preagg_cost_synopsis_to_family_meta, sift_preagg_sample_soa_cube, sift_preagg_summary_open,
};
use sift_pg_f2_scope::preagg::derived_ledger_api::dir::{
    sift_derived_cursor_find, sift_derived_cursor_open, sift_derived_dir_read,
};
use sift_pg_f2_scope::preagg::derived_ledger_api::epochs::sift_derived_ledger_read;
use sift_pg_f2_scope::preagg::derived_ledger_api::{sift_derived_get, sift_derived_record};
use sift_pg_f2_scope::preagg::meta::{sift_preagg_family_meta_accum, sift_preagg_family_meta_scale};
use sift_pg_f2_scope::scope::unnest::run::abi::CUnRun;
use sift_pg_f2_scope::scope::unnest::run::sift_rs_unnest_batch;
use sift_pg_f2_storage::host::CSiftF2GranOffer;
use sift_pg_f2_storage::manifest::core_f2::sift_f24_ext_write_allowed;
use sift_pg_f2_storage::manifest::mf::rt_read::{sift_struct_read_begin, sift_struct_read_end};
use sift_pg_f2_storage::manifest::rt::io_meta::{sift_xlog_catch_release, sift_xlog_done};
use sift_pg_f2_storage::storage::col_delta::delta_reader::{CSiftDeltaReader, sift_f2_delta_ops};
use sift_pg_f2_storage::storage::compact::runner::drop_api::sift_manifest_read_parts;
use sift_pg_f2_storage::storage::compact::vacuum_vm::{AggVisState, sift_vm_dirty_overlaps};
use sift_pg_f2_storage::storage::meta::plan::sift_col_meta_tail_apply;
use sift_pg_f2_storage::storage::part::base::api::sift_part_open_desc;
use sift_pg_f2_storage::storage::part::vis::sift_vis_snap_xmin;
use sift_pg_f2_storage::storage::root::rel::meta_ops::sift_col_meta_read_inline;
use sift_pg_f2_storage::storage::root::scan::par_host::CSiftParPartRef;
use sift_pg_sys::pg;
use sift_pg_table::types::{
    CSiftManifestPublish, CSiftPartTailView, CSiftPartitionEntry, CSiftPlanSnapshot, CSiftStructRead, CSiftXlog,
    sift_manifest_publish_unlock,
};
const SIFT_F2_FMT_2_4: u32 = 4;
const SIFT_COMPAT_PACK_OWNERS: u64 = 1 << 23;
const SIFT_F24_PLANNER_COST_SYNOPSIS: u64 = 1 << 53;
const SIFT_F25_COL_SYNOPSIS: u64 = 1 << 60;
const SIFT_F25_SCOPE_SYNOPSIS: u64 = 1 << 61;
const SIFT_META_TAIL_SYNOPSIS_MASK: u64 =
    SIFT_F24_PLANNER_COST_SYNOPSIS | SIFT_F25_COL_SYNOPSIS | SIFT_F25_SCOPE_SYNOPSIS;
const SIFT_PDIM_TS_DAY: u8 = 5;
const SIFT_PDIM_DATE_YEAR: u8 = 18;
const SIFT_AGG_RESID_COLS: i32 = 16;
const SIFT_AGG_JVIRT_VATT: i32 = 3 << 13;
const SIFT_AGG_JVIRT_SPAN: i32 = 1024;
const SIFT_AGG_JTYPE_VATT: i32 = SIFT_AGG_JVIRT_VATT;
const SIFT_AGG_JTEXT_VATT: i32 = SIFT_AGG_JVIRT_VATT + SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JF8_VATT: i32 = SIFT_AGG_JVIRT_VATT + 2 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JB_VATT: i32 = SIFT_AGG_JVIRT_VATT + 3 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JPRES_VATT: i32 = SIFT_AGG_JVIRT_VATT + 4 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JHELD_VATT: i32 = SIFT_AGG_JVIRT_VATT + 5 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JINT_VATT: i32 = SIFT_AGG_JVIRT_VATT + 6 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JMEMBER_VATT: i32 = SIFT_AGG_JVIRT_VATT + 7 * SIFT_AGG_JVIRT_SPAN;
const SIFT_PAGE_PAYLOAD: usize = 8192 - 24;
const SIFT_PARTENTRY_HAS_COL_DELTA: u32 = 1 << 5;
const SIFT_PARTENTRY_TAIL_BACKED: u32 = 1 << 8;
const SIFT_BUF_LOCK_EXCLUSIVE: c_int = 2;
const QTW_IGNORE_RT_SUBQUERIES: c_int = 0x01;
const QTW_IGNORE_CTE_SUBQUERIES: c_int = 0x02;
const QTW_IGNORE_JOINALIASES: c_int = 0x04;
const SIFT_DATEBIN_DAY: i64 = 86_400_000_000;
const SIFT_DATEBIN_MONTH: i64 = -1;
const SIFT_DATEBIN_MINUTE: i64 = 60_000_000;
const SIFT_DATEBIN_HOUR: i64 = 3_600_000_000;
const SIFT_DATEBIN_WEEK: i64 = 7 * SIFT_DATEBIN_DAY;
const SIFT_DATEBIN_QUARTER: i64 = -3;
const SIFT_DATEBIN_YEAR: i64 = -4;
sift_pg_base::pg_extern! {
    fn sift_agg_vet_fetch(v: *mut sift_abi::handles::SiftAggVet, addr: u64) -> bool;
    fn sift_vm_dirty_build(ds: *mut sift_abi::handles::SiftVmDirtySet, heap: *mut HostRel);
    fn sift_manifest_publish_lock(rel: *mut HostRel, mode: c_int) -> CSiftManifestPublish;
    fn sift_col_meta_lock(rel: *mut HostRel, lockmode: c_int) -> pg::Buffer;
    fn sift_pg_pp_note_stat_impl(which: c_int);
    fn sift_derived_part_id(index: *mut HostRel) -> u32;
}
static LEAF_B_CARD_SHM_BYTES: AtomicUsize = AtomicUsize::new(0);
unsafe extern "C" fn leaf_b_card_shm_init(ptr: *mut c_void, _arg: *mut c_void) {
    let n = LEAF_B_CARD_SHM_BYTES.load(Ordering::Relaxed);
    unsafe { ptr::write_bytes(ptr.cast::<u8>(), 0, n) };
}
#[inline]
const fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}
#[cold]
unsafe fn rethrow_pg_error(e: sift_pg_base::pg::PgError) -> ! {
    let err: sift_host::SiftError = e.into();
    let mut eb = SiftErrBuf::zero();
    err.write_text_to_buf(&mut eb);
    let st = err.status();
    drop(err);
    unsafe { sift_pg_base::pg::externs::sift_pg_raise_status(ptr::null_mut(), st, &eb) }
}
#[repr(C)]
struct MapOnlyGranule {
    part_gen: u64,
    g: u32,
}
#[repr(C)]
struct DeltaPartArg {
    rel: *mut HostRel,
    entry: *const CSiftPartitionEntry,
    tail: *const CSiftPartTailView,
    version: u64,
    part: *const c_void,
    xc: *mut c_void,
}
unsafe extern "C" fn leaf_b_skip_other_gran(arg: *mut c_void, o: *const sift_abi::handles::SiftF2GranOffer) -> bool {
    unsafe {
        let only = &*arg.cast::<MapOnlyGranule>();
        let o = &*o.cast::<CSiftF2GranOffer>();
        o.desc.is_null() || (*o.desc).part_gen != only.part_gen || o.g != only.g
    }
}
unsafe extern "C-unwind" fn leaf_b_reads_attno_walk(n: *mut pg::Node, attno: *mut c_void) -> bool {
    if n.is_null() {
        return false;
    }
    unsafe {
        if (*n).type_ == pg::NodeTag::T_Var && i32::from((*n.cast::<pg::Var>()).varattno) == *attno.cast::<i32>() {
            return true;
        }
        pg::expression_tree_walker_impl(n, Some(leaf_b_reads_attno_walk), attno)
    }
}
#[repr(C)]
struct PpWalkCtx {
    mark_cov: unsafe extern "C" fn(*mut c_void, usize, c_int),
    add_rel: unsafe extern "C" fn(*mut c_void, usize, u32),
    state: *mut c_void,
    level: usize,
    record_covered: bool,
}
unsafe extern "C-unwind" fn leaf_b_pp_walk_sub(n: *mut pg::Node, arg: *mut c_void) -> bool {
    if n.is_null() {
        return false;
    }
    unsafe {
        sift_pg_pp_note_stat_impl(1);
        if (*n).type_ == pg::NodeTag::T_SubLink {
            let sl = &*n.cast::<pg::SubLink>();
            if !sl.subselect.is_null() && (*sl.subselect).type_ == pg::NodeTag::T_Query {
                leaf_b_pp_walk_q(sl.subselect.cast(), arg.cast());
            }
            return pg::expression_tree_walker_impl(sl.testexpr, Some(leaf_b_pp_walk_sub), arg);
        }
        if (*n).type_ == pg::NodeTag::T_Query {
            leaf_b_pp_walk_q(n.cast(), arg.cast());
            return false;
        }
        pg::expression_tree_walker_impl(n, Some(leaf_b_pp_walk_sub), arg)
    }
}
unsafe fn leaf_b_pp_walk_q(q: *const pg::Query, c: *mut PpWalkCtx) {
    if q.is_null() {
        return;
    }
    unsafe {
        pg::check_stack_depth();
        let q = &*q;
        let c_ref = &*c;
        if c_ref.record_covered {
            let len = if q.rtable.is_null() { 0 } else { (*q.rtable).length };
            (c_ref.mark_cov)(c_ref.state, ptr::from_ref(q) as usize, len);
        }
        if !q.rtable.is_null() {
            let list = &*q.rtable;
            for i in 0..list.length.max(0) as usize {
                sift_pg_pp_note_stat_impl(1);
                let rte = &*opt_slice(list.elements, i + 1)[i].ptr_value.cast::<pg::RangeTblEntry>();
                if rte.rtekind == pg::RTEKind::RTE_RELATION && rte.relid != 0 {
                    (c_ref.add_rel)(c_ref.state, c_ref.level, rte.relid);
                } else if rte.rtekind == pg::RTEKind::RTE_SUBQUERY && !rte.subquery.is_null() {
                    leaf_b_pp_walk_q(rte.subquery, c);
                }
            }
        }
        if !q.cteList.is_null() {
            let list = &*q.cteList;
            for i in 0..list.length.max(0) as usize {
                sift_pg_pp_note_stat_impl(1);
                let cte = &*opt_slice(list.elements, i + 1)[i].ptr_value.cast::<pg::CommonTableExpr>();
                if !cte.ctequery.is_null() && (*cte.ctequery).type_ == pg::NodeTag::T_Query {
                    leaf_b_pp_walk_q(cte.ctequery.cast(), c);
                }
            }
        }
        if q.hasSubLinks {
            let _ = pg::query_tree_walker_impl(
                ptr::from_ref(q).cast_mut(),
                Some(leaf_b_pp_walk_sub),
                c.cast(),
                QTW_IGNORE_RT_SUBQUERIES | QTW_IGNORE_CTE_SUBQUERIES | QTW_IGNORE_JOINALIASES,
            );
        }
    }
}
#[repr(C)]
struct LateJexprMutCtx {
    slot_raising: unsafe extern "C" fn(*const c_void, c_int) -> c_int,
    make_expr: unsafe extern "C" fn(*const c_void, c_int) -> *mut pg::Expr,
    arg: *const c_void,
    rslot: *const c_int,
}
unsafe extern "C-unwind" fn leaf_b_late_jexpr_mut(n: *mut pg::Node, ctx_raw: *mut c_void) -> *mut pg::Node {
    if n.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        if (*n).type_ == pg::NodeTag::T_Var {
            let ctx = &*ctx_raw.cast::<LateJexprMutCtx>();
            let attno = i32::from((*n.cast::<pg::Var>()).varattno);
            let k = if attno > 0 && attno <= SIFT_AGG_RESID_COLS {
                (ctx.slot_raising)(ctx.arg, opt_slice(ctx.rslot, attno as usize)[(attno - 1) as usize])
            } else {
                -1
            };
            let re = if k >= 0 { (ctx.make_expr)(ctx.arg, k) } else { ptr::null_mut() };
            return if !re.is_null() { re.cast() } else { pg::copyObjectImpl(n.cast()).cast() };
        }
        pg::expression_tree_mutator_impl(n, Some(leaf_b_late_jexpr_mut), ctx_raw)
    }
}
#[inline]
const fn preagg_trunc_stride(kind: u8) -> i64 {
    const STRIDES: [i64; 7] = [
        SIFT_DATEBIN_DAY,
        SIFT_DATEBIN_MONTH,
        SIFT_DATEBIN_MINUTE,
        SIFT_DATEBIN_HOUR,
        SIFT_DATEBIN_WEEK,
        SIFT_DATEBIN_QUARTER,
        SIFT_DATEBIN_YEAR,
    ];
    if kind >= SIFT_PDIM_TS_DAY && kind <= SIFT_PDIM_DATE_YEAR {
        STRIDES[((kind - SIFT_PDIM_TS_DAY) as usize) % STRIDES.len()]
    } else {
        0
    }
}
#[inline]
const fn jvatt_base(jtype: bool, jint: bool, typid: u32) -> i32 {
    if jtype {
        return if typid == BOOLOID { SIFT_AGG_JPRES_VATT } else { SIFT_AGG_JTYPE_VATT };
    }
    if jint {
        return SIFT_AGG_JINT_VATT;
    }
    if typid == FLOAT8OID || typid == FLOAT4OID {
        SIFT_AGG_JF8_VATT
    } else if typid == BOOLOID {
        SIFT_AGG_JB_VATT
    } else if typid == INT8OID {
        SIFT_AGG_JHELD_VATT
    } else {
        SIFT_AGG_JTEXT_VATT
    }
}
macro_rules! agg_leaf_req {
    ($name:ident $(($($input:ident),*))?, [$($field:ident: $ty:ty),*], |$r:ident| $body:expr) => {
        #[derive(Default, Debug, Clone, Copy)]
        pub struct $name {
            $(pub $field: $ty,)*
        }
        #[allow(non_snake_case, unused_macros)]
        macro_rules! $name {
            $(($field) => { $ty };)*
            (@_empty) => {};
        }
        #[allow(dead_code)]
        impl $name {
            $(
                pub fn new($($input: $name!($input)),*) -> Self {
                    Self { $($input,)* ..Self::default() }
                }
            )?
            fn run(mut self, err: Option<&mut SiftErrBuf>) -> (SiftStatus, Self) {
                let $r = &mut self;
                let err_p = err.map_or(ptr::null_mut(), ptr::from_mut);
                let status = unsafe { sift_pg_base::pg::pg_try_eb(err_p, || { $body; }) };
                (status, self)
            }
            #[inline]
            pub unsafe fn query(self) -> Self {
                self.run(None).1
            }
            #[inline]
            pub unsafe fn with_status(self, err: &mut SiftErrBuf) -> (SiftStatus, Self) {
                self.run(Some(err))
            }
            #[inline]
            pub unsafe fn call(&mut self, err: &mut SiftErrBuf) -> SiftStatus {
                unsafe { self.invoke(Some(err)) }
            }
            pub unsafe fn invoke(&mut self, err: Option<&mut SiftErrBuf>) -> SiftStatus {
                let (status, result) = self.run(err);
                *self = result;
                status
            }
        }
    };
}
agg_leaf_req!(ColOps(arg0, arg1), [arg0: *mut sift_abi::handles::SiftAggVet, arg1: *mut HostRel], |r| {
    let v = &mut *r.arg0.cast::<CSiftAggVet>();
    let ops = sift_pg_col::am::index_api::sift_col_ops(r.arg1.as_ref());
    if !ops.is_null() {
        let dh = (*ops.cast::<sift_pg_col::am::relation_access::ColFormatOpsVtbl>()).deletes_heard;
        if !dh.is_null() {
            let f: unsafe extern "C" fn(*mut HostRel, *mut HostRel, *mut sift_abi::HostSnap) -> bool =
                core::mem::transmute(dh);
            if f(r.arg1, v.heap, v.snap) {
                v.heard_xmin = sift_vis_snap_xmin(v.snap);
            }
        }
    }
});
agg_leaf_req!(AggVetFetch(value0, arg0), [arg0: *mut sift_abi::handles::SiftAggVet, value0: u64, flag0: bool], |r| {
    r.flag0 = sift_agg_vet_fetch(r.arg0, r.value0);
});
agg_leaf_req!(VmDirtyBuild(oid1, oid2, arg0, arg1), [arg0: *mut sift_abi::handles::AggVisMap, arg1: *mut HostRel, oid1: u32, oid2: u32, flag0: bool], |r| {
    let m = &mut *r.arg0.cast::<AggVisState>();
    if !m.built {
        let _old = PgMcxtGuard::switch(m.cx.cast());
        sift_vm_dirty_build(ptr::from_mut(&mut m.dirty).cast(), r.arg1);
        m.built = true;
    }
    r.flag0 = !sift_vm_dirty_overlaps(&m.dirty, r.oid1, r.oid2);
});
agg_leaf_req!(AggAccCombine(index0, arg0, arg1, arg2), [arg0: *mut sift_abi::handles::SiftAggSpec, arg1: *mut sift_abi::handles::SiftAggGroup, arg2: *mut sift_abi::acc::Acc, index0: i32], |r| {
    let spec = &*r.arg0.cast::<CSiftAggSpec>();
    let group = &mut *r.arg1.cast::<CSiftAggGroup>();
    let idx = r.index0 as usize;
    let call = &spec.calls[idx];
    let dst = &mut opt_slice_mut(group.sets()[0].plain, idx + 1)[idx];
    let _ = sift_agg_acc_combine(group_acc_op(call), sift_agg_nan_op(call), dst, &*r.arg2);
});
agg_leaf_req!(F2CardViewAlloc(oid1, oid2, oid3, arg0, arg1), [arg0: *mut HostRel, arg1: *mut HostMemCtx, oid1: u32, oid2: u32, oid3: u32], |r| {
    let ncols = r.oid1;
    let nparts = r.oid2;
    let nsample = r.oid3;
    let relid = (*r.arg0.cast::<pg::RelationData>()).rd_id;
    let sz = sift_f2_card_view_size(ncols, nparts, nsample);
    let base = pg::palloc0(sz).cast::<u8>();
    let buf = opt_slice_mut(base, sz);
    let mut off = maxalign(size_of::<CF2CardView>());
    let cols = buf[off..].as_mut_ptr().cast();
    off += maxalign((ncols as usize) * size_of::<sift_pg_agg_plan::plan::cost::model::SiftColCardStats>());
    let parts = buf[off..].as_mut_ptr().cast();
    off += maxalign((nparts as usize) * size_of::<sift_pg_agg_plan::plan::cost::model::SiftCardPartition>());
    let sample = buf[off..].as_mut_ptr().cast();
    off += maxalign((nsample as usize) * size_of::<sift_pg_agg_plan::plan::cost::model::SiftSampleGranule>());
    let col_loaded = buf[off..].as_mut_ptr();
    off += maxalign(ncols as usize);
    let col_zones = buf[off..].as_mut_ptr().cast();
    let fv = &mut *base.cast::<CF2CardView>();
    fv.view.cols = cols;
    fv.view.parts = parts;
    fv.view.sample = sample;
    fv.col_loaded = col_loaded;
    fv.col_zones = col_zones;
    fv.view.col_zones = fv.col_zones.cast();
    fv.view.ensure_col = Some(sift_f2_card_ensure_col);
    fv.cx = r.arg1;
    fv.relid = relid;
    r.arg0 = base.cast();
});
agg_leaf_req!(View(oid0, flag0, arg0), [
    arg0: *mut c_void, arg1: *mut c_void, arg2: *mut sift_abi::handles::SiftCardPartition,
    arg3: *mut sift_abi::handles::SiftSampleGranule, arg4: *mut sift_abi::handles::SiftCardJoint,
    arg5: *mut u8, arg6: *mut sift_abi::ffi::CSiftCardZone, arg7: *mut sift_abi::handles::CardShmKey,
    value0: u64, value1: u64, value2: u64, value3: u64,
    oid0: u32, oid1: u32, oid2: u32, oid3: u32, oid4: u32, oid5: u32,
    index0: i32, index1: i32, index2: i32,
    flag0: bool, flag1: bool, flag2: bool, flag3: bool, flag4: bool
], |r| {
    let fv = &mut *r.arg0.cast::<CF2CardView>();
    if r.flag0 {
        r.arg0 = ptr::from_mut(&mut fv.view).cast();
        r.arg1 = fv.view.cols.cast_mut().cast();
        r.arg2 = fv.view.parts.cast_mut().cast();
        r.arg3 = fv.view.sample.cast_mut().cast();
        r.arg4 = fv.joints.as_mut_ptr().cast();
        r.arg5 = fv.col_loaded;
        r.arg6 = fv.col_zones.cast();
        r.arg7 = ptr::from_mut(&mut fv.shm_key).cast();
        r.value0 = fv.view.total_live_rows;
        r.value1 = fv.view.total_granules;
        r.value2 = fv.view.total_bytes;
        r.value3 = fv.represented_rows;
        r.oid0 = fv.view.ncols;
        r.oid1 = fv.view.nparts;
        r.oid2 = fv.view.nfiles;
        r.oid3 = fv.view.n_sample;
        r.oid4 = fv.nchosen;
        r.oid5 = fv.granules;
        r.index0 = fv.stride as i32;
        r.index1 = fv.view.n_joints as i32;
        r.index2 = 0;
        r.flag0 = fv.all_parts;
        r.flag1 = false;
        r.flag2 = false;
        r.flag3 = false;
        r.flag4 = false;
    } else {
        fv.is_table = r.flag1;
        fv.all_parts = r.flag2;
        fv.needs_chosen = r.oid4 > 0;
        fv.has_shm_key = r.flag3;
        if r.flag3 {
            fv.shm_key = *r.arg1.cast::<CCardShmKey>();
        }
        fv.nchosen = r.oid4;
        fv.granules = r.oid5;
        fv.stride = r.index0 as u32;
        fv.live = r.value0;
        fv.view.total_live_rows = r.value0;
        fv.represented_rows = r.value3;
        fv.view.total_granules = r.value1;
        fv.view.total_bytes = r.value2;
        fv.view.ncols = r.oid1;
        fv.view.nparts = r.oid2;
        fv.view.nfiles = r.oid3;
        fv.view.n_sample = r.index2 as u32;
        fv.view.has_l0 = r.flag4;
        fv.view.n_joints = r.index1 as u32;
        if fv.view.n_joints > 0 {
            fv.view.joints = fv.joints.as_ptr().cast();
        }
    }
});
agg_leaf_req!(F24ExtWriteAllowed(arg0), [arg0: *mut HostRel, flag0: bool], |r| {
    let relam = (*(*r.arg0.cast::<pg::RelationData>()).rd_rel).relam;
    r.flag0 = sift_f24_ext_write_allowed() && !pg::RecoveryInProgress() && sift_derived_kind(relam) == 0;
});
agg_leaf_req!(StructReadBegin(arg0, arg1), [arg0: *mut HostRel, arg1: *mut HostMemCtx], |r| {
    let rel = r.arg0;
    let mut rd = MaybeUninit::<CSiftStructRead>::zeroed();
    let mut ents: *mut CSiftPartitionEntry = ptr::null_mut();
    let mut nents = 0i32;
    let lp = pg::palloc0(size_of::<CSiftPlanSnapshot>()).cast::<CSiftPlanSnapshot>();
    let pl = pg::palloc0(size_of::<SiftPlanPartList>()).cast::<SiftPlanPartList>();
    sift_struct_read_begin(rel, rd.as_mut_ptr());
    let rd_ptr = rd.as_mut_ptr();
    let mut have = false;
    let mut m = MaybeUninit::<sift_f2_manifest::wire::SiftColMetaPageData>::zeroed();
    let res = sift_pg_base::pg::guard(|| {
        let meta = sift_col_meta_read_inline(rel, &mut ents, &mut nents);
        let ok = meta.nscopes == 0
            && meta.npartitions == 1
            && nents == 1
            && !ents.is_null()
            && meta.total_rows > meta.total_dead
            && (*ents).nparts >= 4;
        m.write(meta);
        if ok {
            (*pl).part_id = (*ents).part_id;
            (*pl).manifest_gen = (*ents).manifest_gen;
            if let Some(parts) = sift_manifest_read_parts(&*rel, &*ents) {
                (*pl).nparts = parts.len() as i32;
                (*pl).parts = parts.as_ptr().cast_mut().cast();
                have = (*pl).nparts >= 4;
            }
        }
    });
    sift_struct_read_end(rd_ptr);
    if let Err(e) = res {
        rethrow_pg_error(e);
    }
    if have {
        let m = m.assume_init();
        let loc = (*rel.cast::<pg::RelationData>()).rd_locator;
        (*lp).locator = sift_abi::ffi::CRelFileLocator { spc_oid: loc.spcOid, db_oid: loc.dbOid, rel_number: loc.relNumber };
        (*lp).manifest_version = m.manifest_version;
        (*lp).total_rows = m.total_rows;
        (*lp).total_dead = m.total_dead;
        (*lp).total_bytes = m.total_bytes;
        (*lp).set_partitions(core::slice::from_raw_parts(ents, 1));
        (*lp).set_raw_partlists(pl);
        (*lp).cx = r.arg1;
        r.arg0 = lp.cast();
    } else {
        r.arg0 = ptr::null_mut();
    }
});
agg_leaf_req!(F2CardBuildFull(oid0, flag0, arg0, arg1, arg2), [arg0: *mut HostRel, arg1: *mut sift_abi::handles::SiftPlanSnapshot, arg2: *mut HostMemCtx, oid0: u32, flag0: bool], |r| {
    let rel = r.arg0;
    let out = sift_f2_card_build_full(&*rel, r.flag0, &*r.arg1.cast(), r.arg2.as_ref(), Some(&mut r.oid0));
    r.arg0 = out.cast();
});
agg_leaf_req!(ManifestPublishLock(arg0, arg1, value0, value1, value2, value3), [arg0: *mut HostRel, arg1: *mut u8, value0: u64, value1: u64, value2: u64, value3: u64], |r| {
    let rel = r.arg0;
    let pub_lock = sift_manifest_publish_lock(rel, pg::LWLockMode::LW_EXCLUSIVE.0 as c_int);
    let mut buf: pg::Buffer = 0;
    let xbuf = pg::palloc0(size_of::<CSiftXlog>()).cast::<CSiftXlog>();
    let holdoff = pg::InterruptHoldoffCount;
    let res = sift_pg_base::pg::guard(|| {
        buf = sift_col_meta_lock(rel, SIFT_BUF_LOCK_EXCLUSIVE);
        let page = pg::BufferGetPage(buf);
        let cur = &*opt_slice(page.cast::<u8>(), 24 + size_of::<sift_f2_manifest::wire::SiftColMetaPageData>())[24..]
            .as_ptr()
            .cast::<sift_f2_manifest::wire::SiftColMetaPageData>();
        let owner_extra = if (cur.common.compat_flags & SIFT_COMPAT_PACK_OWNERS) != 0 { 16 } else { 0 };
        let base_sz = size_of::<sift_f2_manifest::wire::SiftColMetaPageData>() + owner_extra + usize::from(cur.inline_len);
        if cur.manifest_version == r.value0
            && u32::from(cur.common.format_minor) >= SIFT_F2_FMT_2_4
            && base_sz + (r.value1 as usize) <= SIFT_PAGE_PAYLOAD
        {
            (*xbuf).index = rel;
            (*xbuf).state = pg::GenericXLogStart(rel.cast()).cast();
            let xpage = pg::GenericXLogRegisterBuffer((*xbuf).state.cast(), buf, 0);
            (*xbuf).buf[0] = buf;
            (*xbuf).page[0] = xpage.cast();
            (*xbuf).full[0] = false;
            (*xbuf).n = 1;
            sift_col_meta_tail_apply(
                xpage.cast(),
                SIFT_F25_COL_SYNOPSIS,
                SIFT_META_TAIL_SYNOPSIS_MASK,
                r.arg1,
                r.value1 as usize,
                r.value2 as usize,
                r.value3 as usize,
            );
            buf = 0;
            sift_xlog_done(xbuf);
            (sift_pg_f2_storage::host::bindings().crt.sift_meta_memo_inval)(rel);
        } else {
            pg::UnlockReleaseBuffer(buf);
            buf = 0;
        }
    });
    if let Err(e) = res {
        sift_xlog_catch_release(xbuf, holdoff, buf);
        if !pub_lock.lock.is_null() {
            sift_manifest_publish_unlock(pub_lock);
        }
        pg::pfree(xbuf.cast());
        rethrow_pg_error(e);
    }
    pg::pfree(xbuf.cast());
    if !pub_lock.lock.is_null() {
        sift_manifest_publish_unlock(pub_lock);
    }
});
agg_leaf_req!(DsmAttach(arg0, value0), [arg0: *mut HostRel, value0: u64, flag0: bool], |r| {
    let bytes = r.value0 as usize;
    LEAF_B_CARD_SHM_BYTES.store(bytes, Ordering::Relaxed);
    r.flag0 = false;
    let rel = r.arg0.cast::<pg::RelationData>();
    let local = (*rel).rd_backend != -1;
    r.arg0 = if pg::RecoveryInProgress() || local {
        ptr::null_mut()
    } else {
        (sift_pg_f2_storage::host::bindings().csys.sift_dsm_attach)(
            c"pg_sift_f2_card_2".as_ptr(),
            bytes,
            leaf_b_card_shm_init,
            &mut r.flag0,
            c"the Format 2.0 planner card summaries".as_ptr(),
            c"sift.shared_cache_kb".as_ptr(),
            false,
        )
        .cast()
    };
});
agg_leaf_req!(AggCardLeaf(oid0, flag1, arg0, arg1), [
    arg0: *mut c_void, arg1: *mut sift_abi::HostIndexOptInfo, arg2: *mut sift_abi::handles::SiftCardStatsView,
    oid0: u32, oid1: u32, index0: i32, index1: i32, index2: i32, flag0: bool, flag1: bool
], |r| {
    if r.flag0 {
        let cr = &*r.arg0.cast::<CCardRel>();
        r.oid0 = cr.schema_hash;
        r.index0 = cr.ncols;
        r.flag0 = cr.timed;
        r.flag1 = false;
        r.arg0 = ptr::null_mut();
        r.arg1 = ptr::null_mut();
        r.arg2 = ptr::null_mut();
        r.index1 = 0;
        r.index2 = 0;
        r.oid1 = 0;
    } else if r.flag1 {
        let ix = &*r.arg1.cast::<pg::IndexOptInfo>();
        r.index1 = -1;
        r.arg0 = ix.indexkeys.cast();
        r.index2 = ix.ncolumns;
    } else {
        r.index0 = sift_agg_card_leaf(sift_pg_base::pg::borrow::PgRef::from_raw(r.arg1), r.index0);
        r.arg0 = if !r.arg2.is_null() { sift_card_col(r.arg2.cast(), r.oid1).cast_mut().cast() } else { ptr::null_mut() };
    }
});
agg_leaf_req!(PartOpenDesc(flag0, arg0, arg1), [arg0: *mut HostRel, arg1: *mut sift_pg_base::abi::CSiftPartDesc, oid1: u32, flag0: bool], |r| {
    let rel = r.arg0;
    let pid = if r.flag0 { sift_derived_part_id(rel) } else { r.oid1 };
    r.arg0 = sift_part_open_desc(rel, r.arg1.cast(), pid).cast();
});
agg_leaf_req!(ParPartEntry(arg0, arg1, arg2, arg3, arg4, arg5), [
    arg0: *mut HostRel, arg1: *mut sift_abi::handles::SiftParPartRef, arg2: *mut sift_abi::handles::SiftPart,
    arg3: *mut sift_abi::handles::SiftXidCache, arg4: *mut sift_abi::handles::SiftDeltaReader, arg5: *mut sift_abi::HostSnap
], |r| {
    let pref = &*r.arg1.cast::<CSiftParPartRef>();
    let mut e = CSiftPartitionEntry::new_zeroed();
    e.part_id = pref.part_id;
    e.l0_slab_blk = pref.l0_slab_blk;
    e.pend_del_blk = pref.pend_del_blk;
    e.flags = pref.entry_flags;
    e.manifest_gen = pref.manifest_gen;
    e.manifest_blk = pref.manifest_blk;
    e.key_lo = pref.key_lo;
    let tail_backed = (pref.entry_flags & SIFT_PARTENTRY_TAIL_BACKED) != 0;
    let mut tv = CSiftPartTailView::new_zeroed();
    tv.tail_blk = if tail_backed { pref.pend_del_blk } else { u32::MAX };
    tv.l0_head = pref.l0_head;
    tv.pd_head = pref.pd_head;
    tv.col_delta = pref.col_delta;
    tv.tail_backed = tail_backed;
    tv.has_col_delta = (pref.entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
    let rd = r.arg4.cast::<CSiftDeltaReader>();
    (*rd).snapshot = r.arg5;
    sift_pg_f2_scope::host::sift_xid_cache_init(r.arg3.cast(), r.arg5);
    let dp = DeltaPartArg {
        rel: r.arg0,
        entry: &e,
        tail: &tv,
        version: pref.manifest_ver,
        part: r.arg2.cast(),
        xc: r.arg3.cast(),
    };
    (sift_f2_delta_ops.open)(rd, ptr::from_ref(&dp).cast());
});
agg_leaf_req!(PreaggCostSynopsisToFamilyMeta(arg0, arg1), [arg0: *mut sift_abi::handles::SiftPreaggCostSynopsis, arg1: *mut sift_abi::handles::SiftPreaggFamilyMeta], |r| {
    sift_preagg_cost_synopsis_to_family_meta(
        r.arg0.cast::<sift_pg_f2_scope::preagg::corr::SiftPreaggCostSynopsisC>().as_ref(),
        &mut *r.arg1.cast(),
    );
});
agg_leaf_req!(DerivedLedgerRead(arg0, arg1, arg2), [arg0: *mut HostRel, arg1: *mut sift_abi::handles::SiftColMetaPageData, arg2: *mut sift_abi::handles::SiftDerivedLedger, flag0: bool], |r| {
    sift_derived_ledger_read(r.arg0, r.arg1.cast(), r.arg2.cast(), r.flag0);
});
agg_leaf_req!(DerivedDirRead(flag0, arg0, arg1, arg2, arg3), [arg0: *mut HostRel, arg1: *mut sift_abi::handles::SiftColMetaPageData, arg2: *mut sift_abi::handles::SiftDerivedLedger, arg3: *mut sift_abi::handles::SiftDerivedRecord, flag0: bool], |r| {
    sift_derived_dir_read(r.arg0, r.arg1.cast(), r.arg2.cast(), r.flag0, r.arg3.cast());
});
agg_leaf_req!(GlobalRecord(ledger, generation), [record: *mut sift_abi::handles::SiftDerivedRecord, ledger: *mut sift_abi::handles::SiftDerivedLedger, generation: u64], |r| {
    r.record = sift_derived_record(r.ledger.cast(), r.generation).cast_mut().cast();
});
agg_leaf_req!(LedgerRecord(ledger, item, index), [record: *mut sift_abi::handles::SiftDerivedRecord, ledger: *mut sift_abi::handles::SiftDerivedLedger, item: *mut sift_abi::handles::SiftDerivedRecord, index: i32], |r| {
    r.record = sift_derived_get(r.ledger.cast(), r.index, r.item.cast()).cast();
});
agg_leaf_req!(DerivedCursorFind(value0, arg0, arg1, arg2), [arg0: *mut HostRel, arg1: *mut sift_abi::handles::SiftColMetaPageData, arg2: *mut sift_abi::handles::SiftDerivedLedger, value0: u64, oid1: u32, flag0: bool], |r| {
    let cur = sift_derived_cursor_open(&*r.arg0, &*r.arg1.cast(), &mut *r.arg2.cast());
    r.arg0 = sift_derived_cursor_find(cur, r.arg2.cast(), r.value0, r.oid1, r.flag0).cast_mut().cast();
});
agg_leaf_req!(HorizonReadGuard(arg0), [arg0: *mut HostRel, flag0: bool], |r| {
    r.flag0 = sift_pg_f2_scope::host::sift_horizon_read_guard(r.arg0);
});
agg_leaf_req!(HorizonReadUnguard(flag0, arg0), [arg0: *mut HostRel, flag0: bool], |r| {
    sift_pg_f2_scope::host::sift_horizon_read_unguard(r.arg0, r.flag0);
});
agg_leaf_req!(PreaggSummaryOpen(arg0, arg1), [arg0: *mut HostRel, arg1: *mut sift_abi::handles::SiftPart], |r| {
    let rel = r.arg0;
    r.arg0 = sift_preagg_summary_open(&*rel, &*r.arg1.cast()).cast_mut().cast();
});
agg_leaf_req!(PreaggSampleSoaCube(oid0, index1, cost0, arg0, arg1), [arg0: *mut HostRel, arg1: *mut sift_abi::handles::SiftPreaggPart, oid0: u32, oid1: u32, index1: i32, cost0: f64], |r| {
    let sm = sift_preagg_sample_soa_cube(&*r.arg0, &*r.arg1.cast(), r.index1, r.cost0);
    r.oid0 = sm.blocks;
    r.oid1 = sm.lead_keys;
    r.cost0 = sm.cells;
    r.arg0 = ptr::null_mut();
    r.arg1 = ptr::null_mut();
    r.index1 = 0;
});
agg_leaf_req!(PreaggFamilyMetaRead(arg0, arg1, arg2), [arg0: *mut HostRel, arg1: *mut sift_abi::handles::SiftPart, arg2: *mut sift_abi::handles::SiftPreaggFamilyMeta, flag0: bool], |r| {
    r.flag0 = sift_preagg_family_meta_read(&*r.arg0, r.arg1.cast::<sift_pg_col::host::types::CSiftPart>().as_ref(), &mut *r.arg2.cast());
});
agg_leaf_req!(PreaggFamilyMetaScale(cost0, arg0), [arg0: *mut sift_abi::handles::SiftPreaggFamilyMeta, cost0: f64], |r| {
    sift_preagg_family_meta_scale(r.arg0.cast::<sift_pg_f2_scope::preagg::meta::SiftPreaggFamilyMeta>().as_mut(), r.cost0);
});
agg_leaf_req!(PreaggFamilyMetaAccum(arg0, arg1), [arg0: *mut sift_abi::handles::SiftPreaggFamilyMeta, arg1: *mut sift_abi::handles::SiftPreaggFamilyMeta], |r| {
    sift_preagg_family_meta_accum(
        r.arg0.cast::<sift_pg_f2_scope::preagg::meta::SiftPreaggFamilyMeta>().as_mut(),
        r.arg1.cast::<sift_pg_f2_scope::preagg::meta::SiftPreaggFamilyMeta>().as_ref(),
    );
});
agg_leaf_req!(AggKeyBin(index1, arg0, arg1, arg2), [arg0: *mut sift_abi::handles::SiftAggPreagg, arg1: *mut sift_abi::handles::PartBind, arg2: *mut sift_abi::handles::SiftVec, index1: i32], |r| {
    let pa = &*r.arg0.cast::<CSiftAggPreagg>();
    let pb = &*r.arg1.cast::<CPartBind>();
    let k = r.index1 as usize;
    let spec = &*pa.spec;
    let mut bin_ptr = ptr::null();
    for i in 0..spec.nbins.max(0) as usize {
        if spec.bin[i].key == r.index1 {
            bin_ptr = ptr::from_ref(&spec.bin[i]);
            break;
        }
    }
    let bin = &*bin_ptr;
    let dim_kind = (*pb.pp).cube[pb.cube as usize].dim_kind[pb.key_dim[k] as usize];
    let truncated = preagg_trunc_stride(dim_kind) != 0;
    let out_date = spec.keys[k].typid == DATEOID;
    let v = &mut *r.arg2.cast::<CSiftVec>();
    let vlen = v.len();
    let out = pa.bin_out[k];
    let b = CSiftDateBin {
        stride_us: bin.stride_us,
        origin: bin.origin,
        date_source: bin.date_source && !truncated,
        out_date,
        stride_status: bin.status,
    };
    let mut bs = CSiftBatchSel::new_zeroed();
    bs.n_raw = vlen as u16;
    bs.n_active = vlen as u16;
    bs.all_active = true;
    for row in 0..vlen {
        bs.mask[row >> 6] |= 1u64 << (row & 63);
    }
    let mut err_row = 0u32;
    let st = sift_datebin_batch(&b, &bs, v, out, &mut err_row);
    sift_datebin_raise(st);
    v.set_i64_data(out, SVEC_I64);
});
agg_leaf_req!(F2PullBegin(arg0, arg1, arg2), [arg0: *mut sift_abi::handles::UnRun, arg1: *mut sift_abi::handles::SiftF2GranOffer, arg2: *mut sift_abi::handles::SiftColPred], |r| {
    let u = &mut *r.arg0.cast::<CUnRun>();
    let offer = &*r.arg1.cast::<CSiftF2GranOffer>();
    let mut sp = u.ps;
    let mut only = MapOnlyGranule { part_gen: (*offer.desc).part_gen, g: offer.g };
    if !r.arg2.is_null() {
        sp.pred = r.arg2.cast();
    }
    sp.zones = ptr::null();
    sp.nzones = 0;
    sp.gran_sink = Some(leaf_b_skip_other_gran);
    sp.gran_arg = ptr::from_mut(&mut only).cast();
    sp.gran_flush = None;
    sp.gran_bail = ptr::null();
    sp.skip_gens = ptr::null();
    sp.nskip_gens = 0;
    sp.skip_slabs = true;
    let sub = sift_f2_pull_begin(&*u.host, offer.snap.as_ref(), &sp);
    loop {
        let b = sift_f2_pull_next(sub.cast::<sift_abi::handles::SiftF2Pull>().as_mut());
        if b.is_null() {
            break;
        }
        if pg::InterruptPending != 0 {
            pg::ProcessInterrupts();
        }
        let mut eb = SiftErrBuf::default();
        let st = sift_rs_unnest_batch(r.arg0.cast(), b.cast(), &mut eb);
        if st != SiftStatus::Ok {
            sift_pg_base::pg::externs::sift_pg_raise_status(ptr::null_mut(), st, &eb);
        }
    }
    sift_f2_pull_end(sub.cast::<sift_abi::handles::SiftF2Pull>().as_mut());
});
agg_leaf_req!(LeafBPpWalkQ(value0, flag0, arg0, arg1, arg2, arg3), [arg0: *mut pg::Query, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, value0: u64, flag0: bool], |r| {
    let mut ctx = PpWalkCtx {
        mark_cov: core::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, usize, c_int)>(r.arg2),
        add_rel: core::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, usize, u32)>(r.arg3),
        state: r.arg1,
        level: r.value0 as usize,
        record_covered: r.flag0,
    };
    leaf_b_pp_walk_q(r.arg0, &mut ctx);
});
agg_leaf_req!(AggMemberVatt(arg0, arg1), [arg0: *mut sift_abi::handles::SiftAggSpec, arg1: *mut sift_abi::handles::AggCol, index1: i32, flag0: bool], |r| {
    let spec = &*r.arg0.cast::<CSiftAggSpec>();
    let c = &*r.arg1.cast::<CAggCol>();
    if c.jmember > 0 || !c.jsonb_cast {
        r.index1 = if c.jmember > 0 {
            SIFT_AGG_JMEMBER_VATT + 2 * (c.jmember - 1) + i32::from(c.jsonb_cast)
        } else {
            jvatt_base(false, c.jint, c.typid) + c.leaf
        };
        r.flag0 = leaf_b_reads_attno_walk(spec.vqual.cast(), ptr::from_mut(&mut r.index1).cast());
    } else {
        r.flag0 = false;
    }
});
agg_leaf_req!(LeafBLateJexprMut(index1, flag0, arg0, arg1, arg2, arg3), [arg0: *mut sift_abi::PgNode, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut i32, index1: i32, flag0: bool], |r| {
    let slot_raising = core::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const c_void, c_int) -> c_int>(r.arg1);
    if r.flag0 {
        r.index1 = slot_raising(r.arg3, r.index1);
    } else {
        let make_expr = core::mem::transmute::<*mut c_void, unsafe extern "C" fn(*const c_void, c_int) -> *mut pg::Expr>(r.arg2);
        let ctx = LateJexprMutCtx { slot_raising, make_expr, arg: r.arg3, rslot: r.arg4 };
        r.arg0 = leaf_b_late_jexpr_mut(r.arg0.cast(), ptr::from_ref(&ctx).cast_mut().cast()).cast();
    }
});
