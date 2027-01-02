//! Globals, testing counters, and PostgreSQL leaf helpers ported from `postgres/buf/derived/deps.c`.

use crate::preagg::derived::check::sift_derived_cell_value;
use crate::preagg::pdl::derived_run::sift_derived_scalar_datum;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicI32};
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicI64, AtomicU64};
use sift_abi::handles::{SiftParLeader, SiftParMember, SiftSpool, SiftSpoolArena};
use sift_abi::{HostRel, PgSharedFileSet};
use sift_host::{SiftError, SqlState};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::ast::bms_iter;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::error::pg_ereport;
#[cfg(feature = "testing")]
use sift_pg_base::pg::error::pg_log;
use sift_pg_base::pg::{externs as pge, pg_try_call};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::manifest::core_io::sift_page_sum_ok;
use sift_pg_f2_storage::manifest::rt::io_meta::{sift_blk_read, sift_page_expect};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftColValue};
use sift_pg_sys::pg::{self, Node};

#[unsafe(no_mangle)]
pub static sift_test_preagg_cancel_runs: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_test_overlay_cancel: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_preagg_read_stats: [AtomicU64; 24] = [const { AtomicU64::new(0) }; 24];
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_preagg_refresh_stats: [AtomicI64; 24] = [const { AtomicI64::new(0) }; 24];
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_fail_relink_rewrite: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_fail_contrib_level: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_preagg_engine_probes: AtomicI64 = AtomicI64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_lookup_reverse_dims: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_merge_width: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_link_reused: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_link_streamed: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_retired_peak: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_full_ledger_walks: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_epoch_pages_read: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_dirty_plan_builds: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_check_base_walks: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_check_base_dirs: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_derived_change_audit: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_derived_request_keys: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_derived_plan_hydrations: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_derived_l1_parts_walked: AtomicU64 = AtomicU64::new(0);

const SIFT_BUF_LOCK_SHARE: c_int = 1;
const SIFT_BUF_LOCK_EXCLUSIVE: c_int = 2;
const SIFT_PT_DERIVED_LINK: u32 = 50;
const SIFT_DERIVED_LINK_MAGIC: u32 = 0x444C_4E4B;
const SIFT_F2_HOST_TABLE: c_int = 1;
const SIFT_COL_MAX_LANES: usize = 8;
const SIFT_CHECK_WHOLE: u64 = u64::MAX;
const FIRST_LOW_INVALID_HEAP_ATTNO: c_int = -7;
const O_RDONLY: c_int = 0;
#[cfg(feature = "testing")]
const SIFT_CP_DERIVED_TAIL_POST_P1_PRE_P2: i32 = 3;
#[cfg(feature = "testing")]
const SIFT_CP_DERIVED_TAIL_POST_P2: i32 = 4;
#[cfg(feature = "testing")]
const SIFT_CP_PROJ_REFRESH_POST_P1_PRE_P2: i32 = 5;

const ST_UTIL_PCT: usize = 17;
const ST_DATA_BYTES: usize = 18;
const ST_META_BYTES: usize = 19;
const ST_SLACK_BYTES: usize = 24;
const ST_SCOPES: usize = 33;
const ST_MAINT_DUE: usize = 36;
const ST_MAINT_FAILURES: usize = 37;
const ST_LAST_MAINT_AT: usize = 38;
const ST_DIRTY_GRANULES: usize = 44;
const ST_STALE_SCOPES: usize = 45;
const ST_STRUCT_PENDING_BLOCKS: usize = 46;
const ST_NCOLS: usize = 47;

#[repr(C)]
struct CSiftPageOpaque {
    page_type: u16,
    flags: u16,
    used: u16,
    pad: u16,
    page_gen: u64,
}

#[repr(C)]
struct CSiftDerivedPredicate {
    estate: *mut pg::EState,
    context: *mut pg::ExprContext,
    qual: *mut pg::ExprState,
    slot: *mut pg::TupleTableSlot,
    attrs: *mut pg::Bitmapset,
}
impl Default for CSiftDerivedPredicate {
    fn default() -> Self {
        Self {
            estate: ptr::null_mut(),
            context: ptr::null_mut(),
            qual: ptr::null_mut(),
            slot: ptr::null_mut(),
            attrs: ptr::null_mut(),
        }
    }
}

#[repr(C)]
struct CSiftDerivedBase {
    rel: pg::Relation,
    store: *mut sift_pg_table::types::CSiftF2Store,
    leaf: *mut i16,
    required: *mut pg::Bitmapset,
}

#[repr(C)]
struct CStatusRow {
    v: [usize; ST_NCOLS],
    nulls: [bool; ST_NCOLS],
    derived_lag: *const c_char,
    check_derived_lag: bool,
}

#[cfg(feature = "testing")]
#[repr(C)]
struct CPdlRefreshIoSnap {
    io: pg::BufferUsage,
    wal: pg::WalUsage,
}

#[repr(C)]
struct CSiftXlogRaw {
    index: pg::Relation,
    state: *mut pg::GenericXLogState,
    n: c_int,
    buf: [pg::Buffer; 4],
    page: [pg::Page; 4],
    full: [bool; 4],
}

unsafe extern "C-unwind" {
    fn sift_col_meta_lock(rel: *mut HostRel, lockmode: c_int) -> i32;
}

#[inline]
unsafe fn page_opaque(page: *const u8) -> &'static CSiftPageOpaque {
    unsafe { &*page.add(sift_abi::SIFT_RS_BLCKSZ - size_of::<CSiftPageOpaque>()).cast::<CSiftPageOpaque>() }
}

#[inline]
unsafe fn page_data(page: *const u8) -> *const u8 {
    unsafe { page.add(size_of::<pg::PageHeaderData>()) }
}

unsafe extern "C" fn pdl_check_fsm_cb(arg: *mut c_void) {
    let _ = sift_pg_f2_storage::manifest::fsm::rt_release::sift_fsm_check(unsafe { &*arg.cast::<HostRel>() });
}

unsafe extern "C" fn pdl_check_blocks_cb(arg: *mut c_void) {
    sift_pg_f2_storage::storage::root::check::blocks::sift_f2_check_blocks(unsafe { &*arg.cast::<HostRel>() });
}

unsafe extern "C-unwind" fn pdl_bad_pred_fn(func_oid: pg::Oid, arg: *mut c_void) -> bool {
    unsafe {
        let need_leakproof = *arg.cast::<bool>();
        func_oid >= pg::FirstNormalObjectId
            || (need_leakproof && !pg::get_func_leakproof(func_oid))
            || pg::func_volatile(func_oid) != pg::PROVOLATILE_IMMUTABLE
    }
}

unsafe extern "C-unwind" fn pdl_bad_pred_walk(node: *mut Node, arg: *mut c_void) -> bool {
    unsafe {
        !node.is_null()
            && (pg::check_functions_in_node(node, Some(pdl_bad_pred_fn), arg)
                || pg::expression_tree_walker_impl(node, Some(pdl_bad_pred_walk), arg))
    }
}

fn col_def_value_lanes(d: &sift_pg_table::types::CColDef) -> usize {
    const SIFT_COLT_VARLENA: u8 = 5;
    let arrlen_head = d.r#type == SIFT_COLT_VARLENA && d.lanes == 2 && (d.flags & 0x0004) == 0;
    let has_shape = d.lane == 0 && d.r#type == SIFT_COLT_VARLENA && (d.flags & 0x0004) != 0;
    if arrlen_head || has_shape || d.lanes < 2 { 1 } else { usize::from(d.lanes) }
}

pub(super) fn sift_pdl_pg_read_link(
    p0: *mut HostRel,
    p1: *mut c_void,
    u0: u64,
    u1: u64,
) -> Result<(u64, u64), SiftError> {
    unsafe {
        pg_try_call(|| {
            let blk = u0 as u32;
            let buf = sift_blk_read(&*p0, blk, SIFT_BUF_LOCK_SHARE);
            let pg_ptr = pg::BufferGetPage(buf).cast::<u8>();
            opt_slice_mut(p1.cast::<u8>(), sift_abi::SIFT_RS_BLCKSZ)
                .copy_from_slice(opt_slice(pg_ptr, sift_abi::SIFT_RS_BLCKSZ));
            pg::UnlockReleaseBuffer(buf);
            let page_arr = &*p1.cast::<[u8; sift_abi::SIFT_RS_BLCKSZ]>();
            sift_page_expect(&*p0, page_arr, blk, SIFT_PT_DERIVED_LINK, u1, 0);
            let ok = u64::from(sift_page_sum_ok(Some(page_arr)));
            let used = u64::from(page_opaque(p1.cast::<u8>()).used);
            (ok, used)
        })
    }
}

pub(super) fn sift_pdl_pg_verify_link(
    p0: *mut HostRel,
    p1: *mut c_void,
    u0: u64,
    u1: u64,
) -> Result<(u64, u64), SiftError> {
    unsafe {
        pg_try_call(|| {
            let blk = u0 as u32;
            let buf = sift_blk_read(&*p0, blk, SIFT_BUF_LOCK_SHARE);
            let pg_ptr = pg::BufferGetPage(buf).cast::<u8>();
            opt_slice_mut(p1.cast::<u8>(), sift_abi::SIFT_RS_BLCKSZ)
                .copy_from_slice(opt_slice(pg_ptr, sift_abi::SIFT_RS_BLCKSZ));
            pg::UnlockReleaseBuffer(buf);
            let page_arr = &*p1.cast::<[u8; sift_abi::SIFT_RS_BLCKSZ]>();
            sift_page_expect(&*p0, page_arr, blk, SIFT_PT_DERIVED_LINK, u1, 0);
            let ok = u64::from(sift_page_sum_ok(Some(page_arr)));
            let used = u64::from(page_opaque(p1.cast::<u8>()).used);
            let magic = ptr::read_unaligned(page_data(p1.cast::<u8>()).cast::<u32>());
            if ok == 0 || magic != SIFT_DERIVED_LINK_MAGIC {
                pg_ereport(
                    pg::ERROR,
                    SqlState::new(b"XX001"),
                    &format!("Block {blk} has an invalid derived link page checksum or magic."),
                    None,
                );
            }
            (ok, used)
        })
    }
}

pub(super) fn sift_pdl_pg_page_type(p0: *mut HostRel, u0: u64) -> Result<(u64, u64), SiftError> {
    unsafe {
        pg_try_call(|| {
            let blk = u0 as u32;
            let buf = sift_blk_read(&*p0, blk, SIFT_BUF_LOCK_SHARE);
            let pg_ptr = pg::BufferGetPage(buf).cast::<u8>();
            let ok = sift_page::page::page_layout_ok(&*pg_ptr.cast::<[u8; sift_abi::SIFT_RS_BLCKSZ]>());
            let (pt, page_gen) = if ok {
                let opq = page_opaque(pg_ptr);
                (u64::from(opq.page_type), if opq.page_type != 0 { opq.page_gen } else { 0 })
            } else {
                (0, 0)
            };
            pg::UnlockReleaseBuffer(buf);
            (pt, page_gen)
        })
    }
}

pub(super) fn sift_pdl_pg_predicate_init(p0: *mut c_void, p1: *mut c_void, p2: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            let p = &mut *p2.cast::<CSiftDerivedPredicate>();
            *p = CSiftDerivedPredicate::default();
            if !p1.is_null() {
                p.estate = pg::CreateExecutorState();
                p.context = pg::CreateExprContext(p.estate);
                p.qual = pg::ExecPrepareQual(p1.cast(), p.estate);
                let desc = sift_pg_sys::pg_relation_desc(p0.cast());
                p.slot = pg::MakeSingleTupleTableSlot(desc.cast(), &raw const pg::TTSOpsVirtual);
                let natts = sift_pg_sys::pg_tupdesc_natts(desc).max(0) as usize;
                opt_slice_mut((*p.slot).tts_isnull, natts).fill(true);
                (*p.context).ecxt_scantuple = p.slot;
                pg::pull_varattnos(p1.cast(), 1, &raw mut p.attrs);
            }
        })
    }
}

pub(super) fn sift_pdl_pg_f2_slot_patch_datum(
    i2: i64,
    p0: *const c_void,
    p1: *mut c_void,
    p2: *const c_void,
    p3: *mut c_void,
    u0: u64,
) -> Result<u64, SiftError> {
    unsafe {
        pg_try_call(|| {
            let st = &*p0.cast::<sift_pg_table::types::CSiftF2Store>();
            let leaf = i2 as usize;
            let val = &*p2.cast::<SiftColValue>();
            let att = p1.cast::<pg::FormData_pg_attribute>();
            if (*st.host).host_kind == SIFT_F2_HOST_TABLE {
                let patch = sift_pg_base::abi::CSiftColDeltaPatch {
                    vlen: u0 as u16,
                    val_bits: val.v.i as u64,
                    ..Default::default()
                };
                sift_pg_table::f2::api_slot_vac::sift_f2_slot_patch_datum(
                    st,
                    att.cast(),
                    *st.kinds.add(leaf),
                    *st.scales.add(leaf),
                    &raw const patch,
                    p3.cast(),
                ) as u64
            } else {
                let def = (*st.schema).cols().as_ptr().add(leaf).cast::<SiftColDef>();
                crate::host::sift_col_values_datum(def, (*att).atttypid, (*att).attlen, (*att).attbyval, val, p3.cast())
                    as u64
            }
        })
    }
}

pub(super) fn sift_pdl_pg_predicate_eval(
    i2: i64,
    p0: *const c_void,
    p1: *const c_void,
    p2: *const c_void,
    p3: *mut c_void,
) -> Result<u64, SiftError> {
    unsafe {
        pg_try_call(|| {
            let p = &*p0.cast::<CSiftDerivedPredicate>();
            let base = &*p1.cast::<CSiftDerivedBase>();
            let r = i2 as c_int;
            ((*(*p.slot).tts_ops).clear.unwrap_unchecked())(p.slot);
            pge::MemoryContextReset((*p.context).ecxt_per_tuple_memory.cast());
            for bit in bms_iter(p.attrs) {
                let att = (bit + FIRST_LOW_INVALID_HEAP_ATTNO) as usize;
                let leaf = *base.leaf.add(att) as usize;
                let cell =
                    sift_pg_f2_storage::storage::l0::rowbuf::buf_granule::sift_rowbuf_cell(p2.cast(), leaf as c_int, r);
                if cell.tag != 0 {
                    *p3.cast::<bool>() = true;
                    return 0;
                }
                *(*p.slot).tts_isnull.add(att - 1) = cell.isnull;
                if !cell.isnull {
                    let fa = sift_pg_sys::pg_tupdesc_full_attr((*p.slot).tts_tupleDescriptor.cast(), att - 1)
                        .cast::<pg::FormData_pg_attribute>();
                    let st = &*base.store;
                    let col_def = &(*st.schema).cols()[leaf];
                    let def = (&raw const *col_def).cast::<SiftColDef>();
                    let lanes = col_def_value_lanes(col_def);
                    let datum = if (*st.host).host_kind == SIFT_F2_HOST_TABLE || lanes == 1 {
                        let cell_copy = ptr::read((&raw const cell).cast::<sift_pg_base::abi::sift_types::CSiftCell>());
                        sift_derived_scalar_datum(
                            &*base.store.cast(),
                            &mut *fa.cast_mut().cast(),
                            leaf as c_int,
                            cell_copy,
                            (*p.context).ecxt_per_tuple_memory.cast::<sift_abi::HostMemCtx>().as_mut(),
                        ) as usize
                    } else {
                        let mut vals: [SiftColValue; SIFT_COL_MAX_LANES] =
                            [FromZeros::new_zeroed(); SIFT_COL_MAX_LANES];
                        for l in 0..lanes {
                            let lc = sift_pg_f2_storage::storage::l0::rowbuf::buf_granule::sift_rowbuf_cell(
                                p2.cast(),
                                (leaf + l) as c_int,
                                r,
                            );
                            let v = sift_derived_cell_value(&*(&raw const lc).cast(), *st.kinds.add(leaf + l));
                            vals[l] = ptr::read((&raw const v).cast::<SiftColValue>());
                        }
                        crate::host::sift_col_values_datum(
                            def,
                            (*fa).atttypid,
                            (*fa).attlen,
                            (*fa).attbyval,
                            vals.as_ptr(),
                            (*p.context).ecxt_per_tuple_memory.cast(),
                        )
                    };
                    *(*p.slot).tts_values.add(att - 1) = datum;
                } else {
                    *(*p.slot).tts_values.add(att - 1) = 0;
                }
            }
            pg::ExecStoreVirtualTuple(p.slot);
            let mut isnull = false;
            let eval = ((*p.qual).evalfunc.unwrap_unchecked())(p.qual, p.context, &raw mut isnull);
            u64::from(!isnull && eval != 0)
        })
    }
}

pub(super) fn sift_pdl_pg_pdl_bad_pred_walk(p0: *mut c_void, u0: u64) -> Result<u64, SiftError> {
    unsafe {
        pg_try_call(|| {
            let mut req = u0 != 0;
            u64::from(!pdl_bad_pred_walk(p0.cast(), (&raw mut req).cast()))
        })
    }
}

pub(super) fn sift_pdl_pg_col_meta_lock(
    p0: *mut HostRel,
    p1: *mut c_void,
    p2: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try_call(|| {
            let buf = sift_col_meta_lock(p0, SIFT_BUF_LOCK_EXCLUSIVE);
            *p2.cast::<pg::FullTransactionId>() = pg::ReadNextFullTransactionId();
            let rel = p0.cast::<pg::RelationData>();
            let state = pg::GenericXLogStart(rel);
            let page = pg::GenericXLogRegisterBuffer(state, buf, 0);
            *p1.cast::<CSiftXlogRaw>() = CSiftXlogRaw {
                index: rel,
                state,
                n: 1,
                buf: [buf, 0, 0, 0],
                page: [page, ptr::null_mut(), ptr::null_mut(), ptr::null_mut()],
                full: [false; 4],
            };
            page.cast()
        })
    }
}

pub(super) fn sift_pdl_pg_inspect_maintain_table_acl(p0: *mut HostRel, u0: u64) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            crate::host::sift_inspect_maintain_table_acl(p0.as_ref());
            let oid = u0 as u32;
            let partitioned = pg::get_rel_relkind(oid) == pg::RELKIND_PARTITIONED_INDEX;
            let name = pg::get_rel_name(oid);
            crate::host::sift_refuse_partitioned_index(partitioned, name);
        })
    }
}

pub(super) fn sift_pdl_pg_inspect_require_ready(
    p0: *mut c_void,
    p1: *mut HostRel,
    p2: *mut HostRel,
    p3: *mut c_void,
    u0: u64,
) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            let mut err = sift_pg_base::abi::engine::CErrCtx::new_zeroed();
            let mut ctx: [*mut c_void; 2] = [p1.cast(), p2.cast()];
            crate::host::sift_inspect_require_ready(p2);
            crate::host::sift_errctx_push_diagnostic(&raw mut err, u0 as u32);
            let cb: unsafe extern "C" fn(*mut c_void) = ptr::read((&raw const p3).cast());
            if crate::host::sift_check_step(p0, SIFT_CHECK_WHOLE, pdl_check_fsm_cb, p2.cast())
                && crate::host::sift_check_step(p0, SIFT_CHECK_WHOLE, cb, ctx.as_mut_ptr().cast())
            {
                let _ = crate::host::sift_check_step(p0, SIFT_CHECK_WHOLE, pdl_check_blocks_cb, p2.cast());
            }
            crate::host::sift_errctx_pop(&raw mut err);
        })
    }
}

pub(super) fn sift_pdl_pg_agg_arms_noted(p0: *mut HostRel, p1: *const c_void, u0: u64) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            if sift_pg_agg_plan::plan::pb::refuse::sift_agg_arms_noted() {
                let idx = p0.cast::<pg::RelationData>();
                let c = sift_f2_agg::preagg_abi_types::CSiftRefusalCandidate {
                    indexoid: (*idx).rd_id,
                    amoid: (*(*idx).rd_rel).relam,
                    cube_ordinal: -1,
                    _pad0: 0,
                    coverage: -1.0,
                    linked_ratio: -1.0,
                };
                let ar = PgRef::from_raw(p1.cast::<c_char>());
                let dt = PgRef::from_raw(pge::sift_r3_host_rel_name(p0));
                sift_pg_agg_plan::plan::pb::exports::sift_agg_arm_candidate_refused(ar, Some(&c), u0 as u32, dt, false);
            }
        })
    }
}

pub(super) fn sift_pdl_pg_status_row(
    p0: *mut c_void,
    p1: *const c_void,
    p2: *const c_void,
    p3: *const c_void,
    u0: u64,
) -> Result<(), SiftError> {
    use sift_maint::csys_sql_status_records::*;
    unsafe {
        pg_try_call(|| {
            let row = &mut *p0.cast::<CStatusRow>();
            let meta = &*p1.cast::<sift_f2_manifest::wire::SiftColMetaPageData>();
            let v = opt_slice(p2.cast::<i64>(), 11);
            let st = opt_slice(p3.cast::<*const c_char>(), 5);
            let put = |row: &mut CStatusRow, col: usize, d: usize| {
                row.v[col] = d;
                row.nulls[col] = false;
            };
            let put_text = |row: &mut CStatusRow, col: usize, s: *const c_char| {
                put(row, col, pg::cstring_to_text(s) as usize);
            };
            put(row, ST_FORMAT_MAJOR, meta.common.format_major as usize);
            put(row, ST_FORMAT_MINOR, meta.common.format_minor as usize);
            if !st[0].is_null() {
                put_text(row, ST_FORMAT_NOTE, st[0]);
            }
            if !st[1].is_null() {
                row.derived_lag = st[1];
            }
            put_text(row, ST_STATE, st[2]);
            if !st[3].is_null() {
                put_text(row, ST_MAINT_DUE, st[3]);
            }
            put(row, ST_LIVE_ROWS, v[0] as usize);
            if v[0] > 0 {
                put(row, ST_B_PER_ROW, crate::host::sift_api_ratio(v[1].max(0) as u64, v[0] as u64));
            }
            if v[1] > 0 {
                let used = v[1] - v[2] - if (u0 & 1) != 0 { v[3] } else { 0 };
                put(row, ST_UTIL_PCT, crate::host::sift_api_percent(used.max(0) as u64, v[1] as u64));
            }
            put(row, ST_DATA_BYTES, v[4] as usize);
            put(row, ST_META_BYTES, (v[1] - v[4] - v[2] - v[3]).max(0) as usize);
            put(row, ST_FREE_BYTES, v[2] as usize);
            put(row, ST_REUSABLE_BYTES, v[5] as usize);
            if (u0 & 1) != 0 {
                put(row, ST_SLACK_BYTES, v[3] as usize);
            }
            put(row, ST_DIRTY_ROWS, if (u0 & 2) != 0 { v[6] as usize } else { 0 });
            put(row, ST_DEAD_ROWS, 0);
            if (u0 & 2) != 0 {
                put(row, ST_DIRTY_GRANULES, v[7] as usize);
            }
            if (u0 & 4) != 0 {
                put(row, ST_SCOPES, (v[8] as i16) as u16 as usize);
                put(row, ST_STALE_SCOPES, (v[9] as i16) as u16 as usize);
            }
            put(row, ST_STRUCT_PENDING_BLOCKS, v[10] as usize);
            put(row, ST_MAINT_RUNNING, usize::from((u0 & 8) != 0));
            put(row, ST_MAINT_FAILURES, meta.failures_consec as u32 as usize);
            if meta.maint_ok_at != 0 {
                put(row, ST_LAST_MAINT_AT, meta.maint_ok_at as usize);
            }
            if meta.last_shrink_at != 0 {
                put(row, ST_LAST_SHRINK_AT, meta.last_shrink_at as usize);
            }
            if !st[4].is_null() {
                put_text(row, ST_SHRINK_BLOCKED_BY, st[4]);
            }
        })
    }
}

pub(super) fn sift_pdl_pg_tail_move_crash(u0: u64) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    if u0 != 0 {
        return pg_try_call(|| crate::host::sift_crash_point(SIFT_CP_DERIVED_TAIL_POST_P1_PRE_P2));
    }
    let _ = u0;
    Ok(())
}

pub(super) fn sift_pdl_pg_crash_point() -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    return pg_try_call(|| crate::host::sift_crash_point(SIFT_CP_DERIVED_TAIL_POST_P2));
    #[cfg(not(feature = "testing"))]
    Ok(())
}

pub(super) fn sift_pdl_pg_ledger_crash(u0: u64) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    if u0 != 0 {
        return pg_try_call(|| crate::host::sift_crash_point(SIFT_CP_PROJ_REFRESH_POST_P1_PRE_P2));
    }
    let _ = u0;
    Ok(())
}

pub(super) fn sift_pdl_pg_test_phase_wait(u0: u64) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    return unsafe { pg_try_call(|| pge::sift_test_phase_wait_id(u0 as c_int)) };
    #[cfg(not(feature = "testing"))]
    {
        let _ = u0;
        Ok(())
    }
}

pub(super) fn sift_pdl_pg_get_current_timestamp(p0: *mut c_void) -> Result<i64, SiftError> {
    pg_try_call(|| {
        #[cfg(feature = "testing")]
        // SAFETY: `p0` is null-checked before dereferencing as `CPdlRefreshIoSnap`.
        unsafe {
            if !p0.is_null() {
                let snap = &mut *p0.cast::<CPdlRefreshIoSnap>();
                snap.io = pge::pgBufferUsage;
                snap.wal = pge::pgWalUsage;
            }
        }
        let _ = p0;
        pg::GetCurrentTimestamp()
    })
}

pub(super) fn sift_pdl_pg_elog(p0: *const c_void, u0: u64) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    if u0 != 0 && !p0.is_null() {
        return unsafe {
            pg_try_call(|| {
                let io = &*p0.cast::<CPdlRefreshIoSnap>();
                let msg = format!(
                    "sift preagg io: hits={} reads={} dirty={} writes={} wal={} temp_in={} temp_out={}",
                    pge::pgBufferUsage.shared_blks_hit - io.io.shared_blks_hit,
                    pge::pgBufferUsage.shared_blks_read - io.io.shared_blks_read,
                    pge::pgBufferUsage.shared_blks_dirtied - io.io.shared_blks_dirtied,
                    pge::pgBufferUsage.shared_blks_written - io.io.shared_blks_written,
                    pge::pgWalUsage.wal_bytes - io.wal.wal_bytes,
                    pge::pgBufferUsage.temp_blks_read - io.io.temp_blks_read,
                    pge::pgBufferUsage.temp_blks_written - io.io.temp_blks_written,
                );
                pg_log(14, &msg);
            })
        };
    }
    let _ = (p0, u0);
    Ok(())
}

pub(super) fn sift_pdl_pg_api_shrink_blocked_by(
    p0: *mut c_void,
    u0: u64,
    u2: u64,
    u3: u64,
) -> Result<(*mut c_void, u64, u64), SiftError> {
    unsafe {
        pg_try_call(|| {
            let rel = &*p0.cast::<HostRel>();
            let why = crate::host::sift_fsm_shrink_block(rel, u0 as u16) as u16;
            let s = (sift_pg_f2_storage::host::bindings().csys.sift_api_shrink_blocked_by)(why);
            let busy = u64::from(sift_pg_f2_storage::manifest::core_f2::sift_f2_maintenance_busy(p0.cast()));
            let tail = sift_pg_f2_storage::manifest::fsm::entry::sift_fsm_tail_blocks_fast(rel, u2 as u32, u3 as u32);
            (s.cast_mut().cast(), busy, tail)
        })
    }
}

pub(super) fn sift_pdl_pg_buf_file_create_file_set(
    p0: *mut c_void,
    p1: *const c_char,
    p2: *const c_void,
    p3: *const c_void,
    p4: *mut c_void,
    u0: u64,
    u1: u64,
    u2: u64,
) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            let files = p0.cast::<pg::SharedFileSet>();
            let f = pg::BufFileCreateFileSet(&raw mut (*files).fs, p1);
            pg::BufFileWrite(f, p2.cast(), u0 as usize);
            if !p3.is_null() {
                pg::BufFileWrite(f, p3.cast(), u1 as usize);
            }
            if !p4.is_null() && u2 > 0 {
                pg::BufFileWrite(f, p4.cast(), u2 as usize);
            }
            pg::BufFileExportFileSet(f);
            pg::BufFileClose(f);
        })
    }
}

pub(super) fn sift_pdl_pg_read_range(
    p0: *mut PgSharedFileSet,
    p1: *const c_char,
    u0: u64,
) -> Result<*mut u8, SiftError> {
    unsafe {
        pg_try_call(|| {
            let files = p0.cast::<pg::SharedFileSet>();
            let f = pg::BufFileOpenFileSet(&raw mut (*files).fs, p1, O_RDONLY, false);
            let buf = pg::palloc(u0 as usize);
            pg::BufFileReadExact(f, buf, u0 as usize);
            pg::BufFileClose(f);
            buf.cast()
        })
    }
}

pub(super) fn sift_pdl_pg_read_links(
    p0: *mut PgSharedFileSet,
    p1: *const c_char,
) -> Result<(i64, *mut u8, u64), SiftError> {
    unsafe {
        pg_try_call(|| {
            let files = p0.cast::<pg::SharedFileSet>();
            let f = pg::BufFileOpenFileSet(&raw mut (*files).fs, p1, O_RDONLY, false);
            #[cfg(feature = "testing")]
            crate::host::sift_f2_build_add_derived_temp(pg::BufFileSize(f) as u64);
            let mut rows: u64 = 0;
            let mut n: c_int = 0;
            pg::BufFileReadExact(f, (&raw mut rows).cast(), size_of::<u64>());
            pg::BufFileReadExact(f, (&raw mut n).cast(), size_of::<c_int>());
            let recs = if n > 0 {
                let bytes = (n as usize) * size_of::<crate::f2::preagg::derived::abi::SiftDerivedRecord>();
                let mem = pg::palloc(bytes);
                pg::BufFileReadExact(f, mem, bytes);
                mem.cast()
            } else {
                ptr::null_mut()
            };
            pg::BufFileClose(f);
            (i64::from(n), recs, rows)
        })
    }
}

pub(super) fn sift_pdl_pg_shared_file_set_init(
    p0: *mut PgSharedFileSet,
    p1: *mut SiftParLeader,
) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| pg::SharedFileSetInit(p0.cast(), p1.cast())) }
}

pub(super) fn sift_pdl_pg_shared_file_set_attach(p0: *mut PgSharedFileSet, p1: *mut c_void) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| pg::SharedFileSetAttach(p0.cast(), p1.cast())) }
}

pub(super) fn sift_pdl_pg_par_enter(u0: u64) -> Result<*mut SiftParLeader, SiftError> {
    pg_try_call(|| crate::host::sift_par_enter(u0 != 0).cast())
}

pub(super) fn sift_pdl_pg_par_setup(
    i2: i64,
    p0: *mut SiftParLeader,
    p1: *const c_char,
    p2: *mut sift_abi::HostSnap,
    u0: u64,
    u1: u64,
) -> Result<u64, SiftError> {
    unsafe {
        pg_try_call(|| u64::from(crate::host::sift_par_setup(p0.cast(), p1, i2 as c_int, u0 as usize, u1 as usize, p2)))
    }
}

pub(super) fn sift_pdl_pg_par_launch(
    i2: i64,
    p0: *mut SiftParLeader,
    p1: *const c_char,
    p2: *mut HostRel,
    p3: *mut SiftParMember,
) -> Result<u64, SiftError> {
    unsafe { pg_try_call(|| u64::from(crate::host::sift_par_launch(p0.cast(), p1, p2, i2 as c_int, p3.cast()))) }
}

pub(super) fn sift_pdl_pg_par_barrier_await(i2: i64, p0: *mut SiftParMember) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| crate::host::sift_par_barrier_await(p0.cast(), i2 as c_int, pg::PG_WAIT_EXTENSION)) }
}

pub(super) fn sift_pdl_pg_par_barrier_arrive(p0: *mut SiftParMember) -> Result<u64, SiftError> {
    unsafe { pg_try_call(|| u64::from(crate::host::sift_par_barrier_arrive(p0.cast(), pg::PG_WAIT_EXTENSION))) }
}

pub(super) fn sift_pdl_pg_par_barrier_lead(p0: *mut SiftParMember) -> Result<(), SiftError> {
    unsafe { pg_try_call(|| crate::host::sift_par_barrier_lead(p0.cast(), pg::PG_WAIT_EXTENSION)) }
}

pub(super) fn sift_pdl_pg_spool_shared(
    p0: *mut SiftSpoolArena,
    p1: *mut PgSharedFileSet,
    p3: *const c_char,
) -> Result<*mut SiftSpool, SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_pg_core::sys::runtime::spool::sift_spool_shared(
                p0.cast(),
                (&raw mut (*p1.cast::<pg::SharedFileSet>()).fs).cast(),
                p3,
            )
            .cast()
        })
    }
}

pub(super) fn sift_pdl_pg_spool_open(
    p0: *mut SiftSpoolArena,
    p1: *mut PgSharedFileSet,
    p3: *const c_char,
    p4: *const c_char,
) -> Result<*mut SiftSpool, SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_pg_core::sys::runtime::spool::sift_spool_open(
                p0.cast(),
                (&raw mut (*p1.cast::<pg::SharedFileSet>()).fs).cast(),
                p3,
                *p4.cast(),
            )
            .cast()
        })
    }
}

pub(super) fn sift_pdl_pg_spool_delete(
    p0: *mut SiftSpoolArena,
    p1: *mut PgSharedFileSet,
    p3: *const c_char,
    p4: *const c_char,
) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            sift_pg_core::sys::runtime::spool::sift_spool_delete(
                p0.cast(),
                (&raw mut (*p1.cast::<pg::SharedFileSet>()).fs).cast(),
                p3,
                *p4.cast(),
            );
        })
    }
}

pub(super) fn sift_pdl_pg_fsm_note_orphans(p0: *mut HostRel) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            let loc = &*(&raw const (*p0.cast::<pg::RelationData>()).rd_locator).cast();
            crate::host::sift_fsm_note_orphans(loc);
        })
    }
}

pub(super) fn sift_pdl_pg_f2_gate() -> Result<(), SiftError> {
    if unsafe { pg::InterruptHoldoffCount } == 0 {
        sift_pg_f2_storage::storage::build::core::pg::build::sift_r3_bld_gate_scan_try()?;
    }
    Ok(())
}

pub(super) fn sift_pdl_pg_buffer_is_valid(p0: *mut c_void) -> Result<u64, SiftError> {
    pg_try_call(|| {
        let buf = sift_pg_f2_storage::manifest::mf::rt_read::sift_struct_read_meta(p0.cast());
        u64::from(buf != 0)
    })
}

pub(super) fn sift_pdl_pg_palloc0(u0: u64, u1: u64) -> Result<u64, SiftError> {
    unsafe {
        pg_try_call(|| {
            let ptr = if u1 != 0 { pg::palloc0(u0 as usize) } else { pg::palloc(u0 as usize) };
            ptr as usize as u64
        })
    }
}
