use crate::c::sift_host_check_interrupts;
use crate::f2::cube::abi::{
    KeyAccC, KeyExclAccC, NodeRecC, PG_MAX_ALLOC_SIZE, SIFT_EMIT_STREAM_NPOOLS,
    SIFT_EMIT_STREAM_POOL_CAP, SIFT_L1_ALL_PURE, SIFT_L1_FULL_SHAPE, SIFT_L1_HAS_IMPURE,
    SIFT_L1_MONTHS_FROM_DAYS, SIFT_L2_HAS_MONTHMAP, SIFT_L2_HAS_MONTHS, SIFT_L2_HAS_NULL_TIME,
    SIFT_L2_NULL_TIME_KNOWN, SIFT_L2_PART_LOCAL, SIFT_L2_SINGLE_L1, SIFT_SCOPE_L1_CAP,
    SIFT_SCOPE_SPILL_BLK, SIFT_SMETA_DSETS, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_EM_DAY_MASKS,
    SIFT_SMETA_ENTITY_MONTH, SIFT_SMETA_LIST_CUBE, SIFT_SMETA_NULL_FILTERED, SIFT_SMETA_TWO_HOP,
    SIFT_TOPK_COMPACT_GRANS, SiftArrivalRangeC, SiftBuildSpecSnapC, SiftBuildViewC, SiftEmitC,
    SiftKeyExclC, SiftKeyNodeRecC, SiftKeyRecC, SiftPartContribWriterC, SiftScopeBaseBinsC,
    SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeGranRefC, SiftScopeL1NodeC,
    SiftScopeMonthCellC, SiftScopeMonthTableC, SiftScopePoolC, SiftScopeSectionC, SiftScopeShapeC,
    SiftScopeSortC, SiftScopeWriteC, SiftScopeYearTableC, StringInfoDataC,
    sift_f2a_allocset_exact_create, sift_f2a_bld_base_bins_of, sift_f2a_bld_cmp_u32_cb,
    sift_f2a_bld_coalesced_cmp_cb, sift_f2a_bld_mem_end, sift_f2a_bld_mem_used,
    sift_f2a_bld_phase_visit, sift_f2a_bld_progress_phase, sift_f2a_bld_register_key_cb,
    sift_f2a_bld_stats_copy, sift_f2a_bld_testing_log_fanout, sift_f2a_bld_zero_time_runs,
    sift_f2a_bytes_read, sift_f2a_bytes_view, sift_f2a_mcxt_delete, sift_f2a_mcxt_delete_release,
    sift_f2a_mcxt_mem_allocated, sift_f2a_mcxt_reset, sift_f2a_mcxt_switch,
    sift_f2a_temp_file_limit,
};
use crate::f2::cube::build_l1::{
    sift_rs_f2a_sbld_encode_l1_node, sift_rs_f2a_sbld_fold_l1_to_l2, sift_sbld_release_open_l1,
};
use crate::f2::cube::build_run::{
    SiftSbldRawIterState, sift_rs_f2a_sbld_raw_close, sift_rs_f2a_sbld_raw_next,
    sift_rs_f2a_sbld_raw_open, sift_rs_f2a_sbld_runs_end,
};
use crate::f2::cube::build_time::{
    sift_rs_f2a_sbld_time_cut, sift_rs_f2a_sbld_time_emit, sift_scope_build_abort,
};
use crate::f2::cube::common::{SIFT_COAL_MEM_BLOOM, SIFT_COAL_MEM_EXACT, SIFT_COAL_MEM_RANGE};
use crate::f2::cube::cube::{
    scube_init_inner, sift_rs_f2a_scube_merge, sift_rs_f2a_smonth_merge,
    sift_rs_f2a_smonth_merge_cube, sift_scube_free, sift_scube_sort, sift_smonth_free,
    sift_smonth_init, sift_smonth_sort,
};
use crate::f2::cube::cubewire::sift_rs_f2a_scube_read_bytes;
use crate::f2::cube::dayblock::{
    sift_rs_f2a_l1_days_read, sift_rs_f2a_l1_excl_fold, sift_rs_f2a_sday_merge,
    sift_rs_f2a_syear_from_months, sift_sday_free, sift_sday_init, sift_sday_sort,
    sift_syear_free,
};
use crate::f2::cube::emit::{scope_l0_entry_bytes, sift_emit_parts, sift_rs_f2a_l2_block_ex};
use crate::f2::cube::emit_stream::{
    SiftEmitStreamState, sift_emit_stream_abort, sift_emit_stream_is_shard,
    sift_emit_stream_mem_used, sift_emit_stream_opt, sift_emit_stream_set_budget,
    sift_emit_stream_set_peak, sift_emit_stream_share_room, sift_rs_f2a_emit_stream_begin,
    sift_rs_f2a_emit_stream_finish, sift_rs_f2a_emit_stream_key_begin,
    sift_rs_f2a_emit_stream_key_finish, sift_rs_f2a_emit_stream_l1_node,
};
use crate::f2::cube::ent_month::sift_rs_f2a_em_finish;
use crate::f2::cube::evict::{
    BLCKSZ, bld_spec, bld_view, sbld_excl_free, sbld_l1_shape, sbld_node_at, sift_rs_f2a_sbld_room,
    sift_rs_f2a_sbld_unspill, strinfo_init,
};
use crate::f2::cube::extrema::{mm_and, mm_any, mm_low_bits};
use crate::f2::cube::heap::{sift_mheap_free, sift_topk_release};
use crate::f2::cube::join_coal::{
    sift_rs_f2a_join_coal_fold_members, sift_rs_f2a_l1_encode_full_ex,
};
use crate::f2::cube::mpost::{sift_rs_f2a_mpost_close, sift_rs_f2a_mpost_finish_source};
use crate::f2::cube::part_contrib::{
    sift_rs_f2a_pcw_close, sift_rs_f2a_pcw_finish, sift_rs_f2a_sbld_pcontrib_fold_key,
    sift_rs_f2a_sbld_pcontrib_prepare,
};
use crate::f2::cube::pool::{
    sift_rs_f2a_scpool_append, sift_rs_f2a_scpool_init, sift_rs_f2a_scpool_init_blk,
    sift_rs_f2a_scpool_seal, sift_rs_f2a_scsort_finish, sift_rs_f2a_scsort_put,
    sift_scpool_attach_budget, sift_scpool_close, sift_scpool_close_unwind, sift_scpool_section,
    sift_scsort_close, sift_scsort_init,
};
use crate::f2::cube::topk::{
    sift_mmap_free, sift_rings_excl_masks, sift_rs_f2a_mmap_write, sift_rs_f2a_rings_write,
};
use crate::f2::cube::{palloc, pfree, set_err};
use crate::host::sift_host_current_mcxt;
use core::cmp::Ordering;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
#[inline]
pub(crate) const fn ext_top2_key_min(row_count: u64) -> u32 {
    if row_count >= 4096 { 128 } else { 0 }
}
use crate::f2::cube::build::scope_independent_slices;
#[inline]
const fn mmap_stored(
    a: &crate::f2::cube::abi::SiftMonthMapAccC,
    ngranules: u32,
    nl2_months: u32,
) -> bool {
    a.n > 0 && (ngranules > 1 || a.n > nl2_months)
}
#[inline]
fn node_ord(x: &NodeRecC, y: &NodeRecC) -> Ordering {
    x.pm_ord
        .cmp(&y.pm_ord)
        .then_with(|| x.d.member_lo.cmp(&y.d.member_lo))
        .then_with(|| x.first_arrival.cmp(&y.first_arrival))
}
#[derive(Copy, Clone)]
pub(crate) struct EndNode {
    block: SiftScopeSectionC,
    refs: [SiftScopeGranRefC; SIFT_SCOPE_L1_CAP],
    nrefs: u32,
    valid: bool,
}
impl EndNode {
    fn empty() -> Self {
        Self {
            block: crate::f2::cube::empty_section(),
            refs: [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP],
            nrefs: 0,
            valid: false,
        }
    }
}
#[repr(u32)]
#[derive(Copy, Clone, Eq, PartialEq)]
enum CoalSrcKind {
    L1Pool = 0,
    Final = 1,
    Pool = 2,
}
#[repr(C)]
#[derive(Copy, Clone)]
struct CoalescedRec {
    node: SiftScopeL1NodeC,
    block_off: u64,
    block_len: u32,
    first_arrival: u32,
    src: CoalSrcKind,
    pad0: u32,
}
sift_pg_base::from_zeros!(CoalescedRec);
pub unsafe extern "C" fn sift_rs_f2a_sbld_coalesced_cmp(a: *const c_void, b: *const c_void) -> i32 {
    let (x, y) = unsafe { (&*a.cast::<CoalescedRec>(), &*b.cast::<CoalescedRec>()) };
    match x
        .node
        .member_lo
        .cmp(&y.node.member_lo)
        .then_with(|| x.first_arrival.cmp(&y.first_arrival))
    {
        Ordering::Less => -1,
        Ordering::Greater => 1,
        Ordering::Equal => 0,
    }
}
fn decode_l1_refs(
    blk: *const c_char,
    ref_len: u32,
    nrefs: u32,
    out: &mut [SiftScopeGranRefC; SIFT_SCOPE_L1_CAP],
) -> Result<(), sift_host::SiftError> {
    crate::f2::cube::decode_gran_refs(blk, ref_len, nrefs, out, "scope build: damaged L1 ref list")
}
fn end_node_section(
    l1_sec: &SiftScopeSectionC,
    nd: &NodeRecC,
    out: &mut SiftScopeSectionC,
) -> Result<(), sift_host::SiftError> {
    if nd.block_off > l1_sec.len || u64::from(nd.block_len) > l1_sec.len - nd.block_off {
        return Err(crate::err_of(
            SiftStatus::ErrInvariant,
            "scope build: L1 block outside pool",
        ));
    }
    let mut block = *l1_sec;
    if !block.p.is_null() {
        block.p = unsafe { block.p.add(nd.block_off as usize) };
    }
    block.len = u64::from(nd.block_len);
    block.off += nd.block_off;
    *out = block;
    Ok(())
}
unsafe fn raw_node_at(
    ev_nodes: *const SiftScopeSectionC,
    ev_n: u32,
    final_node: *const NodeRecC,
    idx: u32,
    out: &mut NodeRecC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if idx == ev_n {
            *out = *final_node;
            return Ok(());
        }
        sbld_node_at(ev_nodes, idx, out)
    }
}
unsafe fn load_end_node_at(
    end: &mut EndNode,
    l1_sec: &SiftScopeSectionC,
    ev_nodes: *const SiftScopeSectionC,
    ev_n: u32,
    final_node: *const NodeRecC,
    final_blk: *const StringInfoDataC,
    idx: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut node: NodeRecC = FromZeros::new_zeroed();
        raw_node_at(ev_nodes, ev_n, final_node, idx, &mut node)?;
        if idx == ev_n {
            let fb = &*final_blk;
            end.block = SiftScopeSectionC {
                p: fb.data.cast_const(),
                len: fb.len as u64,
                off: 0,
                read: ptr::null(),
                arg: ptr::null_mut(),
            };
        } else {
            end_node_section(l1_sec, &node, &mut end.block)?;
        }
        let (owned, bytes) = crate::f2::cube::bytes_view(
            ptr::from_ref(&end.block),
            u64::from(node.d.ref_off),
            u64::from(node.d.ref_len),
        )?;
        let st = decode_l1_refs(
            bytes,
            node.d.ref_len,
            u32::from(node.d.nrefs),
            &mut end.refs,
        );
        if !owned.is_null() {
            pfree(owned);
        }
        st?;
        end.nrefs = u32::from(node.d.nrefs);
        end.valid = true;
        Ok(())
    }
}
unsafe fn view_read_cube_from_block(
    block: &SiftScopeSectionC,
    off: u32,
    len: u32,
    err_msg: &str,
    err: *mut SiftErrBuf,
) -> Result<SiftScopeCubeAccC, SiftStatus> {
    unsafe {
        let (owned, bytes) =
            crate::f2::cube::bytes_view(ptr::from_ref(block), u64::from(off), u64::from(len))
                .map_err(|e| crate::status_of(err, Err(e)))?;
        let mut c = SiftScopeCubeAccC::default();
        let mut ok = false;
        let st = crate::status_of(
            err,
            sift_rs_f2a_scube_read_bytes(bytes, len, &raw mut c, true, true, &mut ok),
        );
        pfree(owned);
        st.into_result()?;
        if !ok {
            return Err(set_err(err, SiftStatus::ErrInvariant, err_msg));
        }
        Ok(c)
    }
}
unsafe fn view_block(
    block: &SiftScopeSectionC,
    off: u32,
    len: u32,
) -> Result<(*mut c_char, *const c_char), sift_host::SiftError> {
    unsafe { crate::f2::cube::bytes_view(ptr::from_ref(block), u64::from(off), u64::from(len)) }
}
unsafe fn decode_merge_block_cube(
    block: &SiftScopeSectionC,
    off: u32,
    len: u32,
    msg: &str,
    err: *mut SiftErrBuf,
    merge_fn: impl FnOnce(&SiftScopeCubeAccC) -> SiftStatus,
) -> SiftStatus {
    unsafe {
        let mut c =
            sift_pg_base::try_status!(value, view_read_cube_from_block(block, off, len, msg, err));
        let st = merge_fn(&c);
        sift_scube_free(&mut c);
        st
    }
}
unsafe fn decode_end_block(
    sp: &SiftBuildSpecSnapC,
    nd: &SiftScopeL1NodeC,
    block: &SiftScopeSectionC,
    c_all: *mut SiftScopeCubeAccC,
    c_months: *mut SiftScopeMonthTableC,
    c_days: *mut SiftScopeDayTableC,
    c_excl: *mut *mut KeyExclAccC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let l1_sh = sbld_l1_shape(sp);
        if !c_all.is_null() {
            crate::try_status!(decode_merge_block_cube(
                block,
                nd.all_cube_off,
                nd.all_cube_len,
                "scope build: damaged L1 all cube during coalesce",
                err,
                |c| { crate::status_of(err, sift_rs_f2a_scube_merge(c_all, c, ptr::null())) },
            ));
        }
        let mcsz = size_of::<SiftScopeMonthCellC>() as u64;
        for j in 0..u32::from(nd.nmonths) {
            let cell: SiftScopeMonthCellC = match crate::f2::cube::read_pod(
                ptr::from_ref(block),
                u64::from(nd.month_dir_off) + u64::from(j) * mcsz,
            )
            .map_err(|e| crate::status_of(err, Err(e)))
            {
                Ok(v) => v,
                Err(st) => return st,
            };
            crate::try_status!(decode_merge_block_cube(
                block,
                cell.cube_off,
                cell.cube_len,
                "scope build: damaged L1 month cube during coalesce",
                err,
                |c| {
                    crate::status_of(
                        err,
                        sift_rs_f2a_smonth_merge_cube(
                            c_months,
                            l1_sh,
                            cell.month_id,
                            c,
                            ptr::null(),
                        ),
                    )
                },
            ));
        }
        if nd.day_len > 0 {
            let from_days = (nd.flags & SIFT_L1_MONTHS_FROM_DAYS) != 0;
            let mut tmp_days = SiftScopeDayTableC::default();
            let dtgt = if from_days {
                sift_sday_init(&raw mut tmp_days);
                (&raw mut tmp_days)
            } else {
                c_days
            };
            let (owned, bytes) = match view_block(block, nd.day_off, nd.day_len)
                .map_err(|e| crate::status_of(err, Err(e)))
            {
                Ok(v) => v,
                Err(st) => {
                    if from_days {
                        sift_sday_free(&raw mut tmp_days);
                    }
                    return st;
                }
            };
            let mut ok = false;
            let st = crate::status_of(
                err,
                sift_rs_f2a_l1_days_read(bytes, nd.day_len, dtgt, &mut ok),
            );
            pfree(owned);
            if !st.is_ok() || !ok {
                if from_days {
                    sift_sday_free(&raw mut tmp_days);
                }
                return if !st.is_ok() {
                    st
                } else {
                    set_err(
                        err,
                        SiftStatus::ErrInvariant,
                        "scope build: damaged L1 day block during coalesce",
                    )
                };
            }
            if from_days {
                crate::try_status!(crate::status_of(
                    err,
                    crate::f2::cube::join::monthmap::merge_and_free_days(
                        &raw mut tmp_days,
                        l1_sh,
                        c_months,
                        c_days
                    )
                ));
            }
        }
        if (sp.flags & SIFT_SMETA_DUAL_EXCL) != 0 && nd.excl_len > 0 {
            if (*c_excl).is_null() {
                let e = palloc(size_of::<KeyExclAccC>(), true).cast::<KeyExclAccC>();
                crate::try_status!(crate::status_of(
                    err,
                    scube_init_inner(&mut (*e).all, l1_sh)
                ));
                *c_excl = e;
            }
            let mut ea = SiftScopeCubeAccC::default();
            let (owned, bytes) = sift_pg_base::try_status!(
                value,
                view_block(block, nd.excl_off, nd.excl_len)
                    .map_err(|e| crate::status_of(err, Err(e)))
            );
            let (mut ok, ce) = (false, *c_excl);
            let st = crate::status_of(
                err,
                sift_rs_f2a_l1_excl_fold(
                    bytes,
                    nd.excl_len,
                    if !c_all.is_null() {
                        (&raw mut ea)
                    } else {
                        ptr::null_mut()
                    },
                    &mut (*ce).months,
                    &mut (*ce).days,
                    &mut ok,
                ),
            );
            pfree(owned);
            crate::try_status!(st);
            if !ok {
                return set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope build: damaged L1 excl block during coalesce",
                );
            }
            if !c_all.is_null() {
                let st = {
                    let st = crate::status_of(
                        err,
                        sift_rs_f2a_scube_merge(&mut (*ce).all, &raw const ea, ptr::null()),
                    );
                    sift_scube_free(&raw mut ea);
                    st
                };
                crate::try_status!(st);
            }
        }
        SiftStatus::Ok
    })
}
unsafe fn fold_coalesced_to_l2(
    b: *mut crate::cube::abi::RustScopeBuild,
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
    c_months: &SiftScopeMonthTableC,
    c_days: &SiftScopeDayTableC,
    c_excl: *const KeyExclAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let l1_sh = sbld_l1_shape(sp);
        let kr = &mut *k;
        if c_months.n > 0 {
            sift_rs_f2a_smonth_merge(&mut kr.l2_months, l1_sh, c_months, ptr::null())?;
        }
        if c_days.n > 0 {
            sift_rs_f2a_sday_merge(&mut kr.l2_days, l1_sh, c_days, ptr::null())?;
        }
        if (sp.flags & SIFT_SMETA_DUAL_EXCL) != 0 && !c_excl.is_null() {
            let ce = &*c_excl;
            if ce.months.n > 0 || ce.days.n > 0 {
                if kr.excl.is_null() {
                    let e = palloc(size_of::<KeyExclAccC>(), true).cast::<KeyExclAccC>();
                    scube_init_inner(&mut (*e).all, l1_sh)?;
                    kr.excl = e;
                }
                let ke = &mut *kr.excl;
                if ce.months.n > 0 {
                    sift_rs_f2a_smonth_merge(&mut ke.months, l1_sh, &ce.months, ptr::null())?;
                }
                if ce.days.n > 0 {
                    sift_rs_f2a_sday_merge(&mut ke.days, l1_sh, &ce.days, ptr::null())?;
                }
            }
        }
        sift_rs_f2a_sbld_time_cut(b, k, false)
    }
}
pub unsafe fn sift_rs_f2a_sbld_l2_from_nodes(
    b: *mut crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
    l1_sec: &SiftScopeSectionC,
    nodes: *const SiftScopeSectionC,
    n: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (sp, l1r) = {
            let v = bld_view(&mut *b);
            (bld_spec(&v), l1_sec)
        };
        for j in 0..n {
            let mut node: NodeRecC = FromZeros::new_zeroed();
            sbld_node_at(nodes, j, &mut node)?;
            let mut block = crate::f2::cube::empty_section();
            end_node_section(l1r, &node, &mut block)?;
            crate::call_host_ptr(|err| sift_host_check_interrupts(err))?;
            decode_end_block(
                &sp,
                &node.d,
                &block,
                ptr::null_mut(),
                &mut (*k).l2_months,
                &mut (*k).l2_days,
                &mut (*k).excl,
            )?;
            sift_rs_f2a_sbld_time_cut(b, k, false)?;
        }
        (*k).l2_from_l1 = false;
        Ok(())
    }
}
pub(crate) mod coalesce;
pub(crate) mod emit;
pub use coalesce::*;
use coalesce::{
    emit_key_nodes_coalesced_stream, emit_node_direct, end_next_key, release_key_acc, settle_key,
    update_stream_room,
};
pub use emit::*;
