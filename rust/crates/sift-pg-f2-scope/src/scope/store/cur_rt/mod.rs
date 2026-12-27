//! Pure-Rust summary currency, watermark/delta checks, parked pair deltas,
//! and scope table locking runtime (replaces 100% of `src/col/f2/scope/cur.c`).

#![allow(private_interfaces)]

use crate::scope::store::Phase;
use crate::scope::store::pg::sift_pg_plan_cache_get;
use crate::scope::store::pg::sift_pg_plan_ensure_inputs;
use crate::scope::store::pg::sift_pg_w4_table_close_nolock;
use crate::scope::store::pg::sift_pg_w4_table_open_fact;
use crate::scope::store::pg::sift_pg_w4_xs_fallback;
use crate::scope::store::pg::sift_pg_w5b_bms_to_bloom;
use crate::scope::store::pg::sift_pg_w5b_deltas_clear_ex;
use crate::scope::store::pg::sift_pg_w5b_maint_snap;
use crate::scope::store::pg::sift_pg_w5b_refresh_for_edits;
use crate::scope::store::pg::sift_pg_w5b_rel_is_scope_am;
use crate::scope::store::pg::sift_pg_w5b_scope_changed;
use crate::scope::store::pg::sift_pg_w5b_scope_stamp_key_of;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::c::sift_host_free;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePairMapC, SiftScopePartMapEntryC};
use crate::f2::cube::route_api::sift_scope_member_keys_exact;
use sift_pg_base::pg::frame::pg_rs_call;

use super::INVALID_BLOCK_NUMBER;
use super::absorb_rt::sift_pg_f2_store_open;
use super::cur_twohop::{sift_rs_f2b_cur_filter_edits, sift_rs_f2b_watermark_resolve};
use super::impact_members::sift_f2s_sorted_members;
use super::mem_replace::sift_f2s_mem_map;
use super::ops_api::{sift_f2s_mem_open, sift_f2s_mem_translate, sift_f2s_mem_translate_stored};
use super::pack_open::CSiftManifestScopeRef;
#[cfg(feature = "testing")]
use super::pg_leaf::debug1_str;
use super::query_rt::{sift_pg_vis_part_inserts_settled, sift_pg_vis_snap_xmin};
use super::scan_storage::CSiftScopeStorage;
use super::scope_open_rt::{
    CScopeLayoutFull, sift_f2_scope_layout, sift_f2s_reads_leaf, sift_f2s_storage_cfg,
};
use super::slot_abi::CPlanSnapshot;
use super::slot_rt::{sift_f2s_gen_map_find, sift_f2s_gen_map_init, sift_f2s_gen_map_put};
use super::storage_api::sift_f2s_key_map;
use super::structs::CScopeParts;
use super::twohop_rt::{CConnKeysFull, sift_f2s_probe_edited};
use super::v3_rt::sift_pg_pairs_multiset;
use crate::scope::store::cfg::api::sift_f2s_cfg;
use crate::scope::store::cfg::api::sift_f2s_index_attrs;
use crate::scope::store::cfg::api::sift_f2s_route_attrs;
use crate::scope::store::cfg::maps::sift_f2s_kept;
use crate::scope::store::cfg::maps::sift_f2s_map_reads;
use crate::scope::store::cfg::structs::CF2Store;
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::cfg::structs::sift_pg_f2_delta_attnum;
use crate::scope::store::cfg::structs::sift_pg_scope_spec_at;
use crate::scope::store::cfg::structs::sift_pg_store_is_table;
use crate::scope::store::chunk::tree_types::CScopeChunkReader;
use crate::scope::store::cow::api::sift_f2_scope_open_ref;
use crate::scope::store::list::meas_rt::sift_f2s_list_reads;
use crate::scope::store::rt::scope_part_at as sift_scope_part_at;
use crate::scope::store::types::CGenMap;
use crate::scope::store::types::sift_pg_rel_locator_copy;

pub mod pair_currency;
pub use self::pair_currency::*;

pub(super) use crate::abi::consts::SIFT_CONN_OVERFLOW;
pub(super) use crate::f2::consts::{
    SIFT_SCOPE_DUE_PAIR_EDITS, SIFT_SMETA_CODED_MEM, SIFT_SMETA_L2_ONLY,
};
pub(super) use crate::f2::scope::common::{
    SIFT_CONN_OK, SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS, SIFT_SCOPEREF_ACTIVE, SIFT_SCOPEREF_PREBUILT,
    SIFT_SMETA_MULTISET, SIFT_SMETA_OPEN_LAZY_TOPK,
};

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CCkptDiffWire {
    pub raw: [u8; 64],
    pub cx: *mut sift_abi::HostMemCtx,
}

const _: () = assert!(size_of::<CCkptDiffWire>() == 72);

use crate::host::sift_conn_keys_free;
use crate::host::sift_conn_why_name;
use crate::host::sift_mem_budget_bytes;
use crate::scope::store::rt::sift_pg_horizon_vac_begin as sift_pg_w4_horizon_begin;
use crate::scope::store::rt::sift_pg_horizon_vac_end as sift_pg_w4_horizon_end;
use crate::scope::store::rt::sift_pg_snap_unregister as sift_pg_w5b_unreg_snap;
use crate::scope::store::rt::sift_pg_w6a_scope_take;
use crate::scope::store::rt::sift_pg_w6b_mcxt_set_parent as sift_pg_w5b_mcxt_reparent;
use crate::scope::store::rt::sift_pg_w6b_top_xact_mcxt as sift_pg_w5b_top_xact_cx;

#[inline]
pub(super) fn sift_pg_w5b_conn_why_name(why: i32) -> *const c_char {
    sift_conn_why_name(why)
}
#[inline]
pub(super) unsafe fn sift_pg_w5b_conn_keys_free(k: *mut CConnKeysFull) {
    unsafe { sift_conn_keys_free(k.cast()) };
}
#[inline]
pub(super) fn sift_pg_w5b_maint_mem_cap() -> u32 {
    sift_mem_budget_bytes(2, 1, 64).min(super::MAX_ALLOC_SIZE / 64) as u32
}
#[inline]
pub(super) unsafe fn sift_pg_w5b_scope_take(
    rel: *mut HostRel,
    ord: i32,
    snap: *mut sift_abi::HostSnap,
    st: *mut u8,
    why_out: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_w6a_scope_take(rel, ord, snap, st.cast(), why_out, err) }
}

use super::pack_open::sift_f2_scope_ref as sift_pg_w4_scope_ref;
use sift_pg_plan_cache_get as sift_pg_w4_plan_cache_get;
#[inline]
unsafe fn sift_scope_dirty_fast(
    m: *const SiftScopeMetaC,
    edits: *const SiftScopePairMapC,
    changed: *const i64,
    nchanged: u32,
    out: *mut *mut c_void,
) -> u32 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::cube::api_io::sift_scope_dirty_fast(
            m,
            edits.cast_mut(),
            changed,
            nchanged,
            out.cast(),
        )
    }
}

use sift_pg_plan_ensure_inputs as sift_pg_w5b_plan_ensure_inputs;

pub(super) unsafe fn object_flagged(
    rel: *mut HostRel,
    ord: i32,
    flag: u8,
    m: *mut SiftScopeMetaC,
    open_flags: u32,
) -> bool {
    let (mut refs, mut n) = (ptr::null_mut::<CSiftManifestScopeRef>(), 0i32);
    unsafe {
        pg_rs_call(rel, |eb| {
            crate::scope::store::types::sift_pg_manifest_read_scopes(rel, &mut refs, &mut n, eb)
        })
    };
    for r in unsafe { sift_pg_base::guard::opt_slice(refs, n.max(0) as usize) } {
        if i32::from(r.scope_ord) == ord && (r.flags & flag) != 0 {
            unsafe { sift_f2_scope_open_ref(rel, r, m.cast(), open_flags) };
            return true;
        }
    }
    false
}

/// Replaces `sift_f2s_object` (`src/col/f2/scope/cur.c`).
pub(crate) unsafe fn sift_f2s_object(
    rel: *mut HostRel,
    ord: i32,
    m: *mut SiftScopeMetaC,
    open_flags: u32,
) -> bool {
    unsafe { object_flagged(rel, ord, SIFT_SCOPEREF_ACTIVE, m, open_flags) }
}

/// Replaces `sift_f2s_prebuilt` (`src/col/f2/scope/cur.c`).
pub(crate) unsafe fn sift_f2s_prebuilt(
    rel: *mut HostRel,
    ord: i32,
    m: *mut SiftScopeMetaC,
) -> bool {
    unsafe { object_flagged(rel, ord, SIFT_SCOPEREF_PREBUILT, m, 0) }
}

/// Replaces `sift_f2s_meta_map` (`src/col/f2/scope/cur.c`).
pub(crate) unsafe fn sift_f2s_meta_map(m: *const SiftScopeMetaC, gm: *mut CGenMap) {
    let np = unsafe { (*m).hdr.nparts };
    unsafe { sift_f2s_gen_map_init(gm, np) };
    for e in 0..np {
        let mut pe = SiftScopePartMapEntryC::default();
        let part = unsafe { sift_scope_part_at(m, e, &mut pe) };
        let pg = unsafe { (*part).part_gen };
        let mut have = 0u32;
        if pg != 0 && !unsafe { sift_f2s_gen_map_find(gm, pg, &mut have) } {
            unsafe { sift_f2s_gen_map_put(gm, pg, e) };
        }
    }
}

pub(super) unsafe fn parts_match(
    plan: &CPlanSnapshot,
    m: &SiftScopeMetaC,
    snap: *mut sift_abi::HostSnap,
    settled: bool,
) -> bool {
    let xmin = unsafe { sift_pg_vis_snap_xmin(snap) };
    let mut gm = CGenMap {
        gen_arr: ptr::null_mut(),
        val_arr: ptr::null_mut(),
        mask: 0,
        _pad: 0,
    };
    unsafe { sift_f2s_meta_map(m, &mut gm) };
    let named: u32 = if gm.gen_arr.is_null() {
        0
    } else {
        (0..=gm.mask as usize)
            .filter(|&i| unsafe { *gm.gen_arr.add(i) } != 0)
            .count() as u32
    };
    let mut found = 0u32;
    for k in 0..plan.npartitions.max(0) as usize {
        if settled {
            if plan.tails.is_null() {
                return false;
            }
            let tail = unsafe { &*plan.tails.add(k) };
            if tail.l0_head != INVALID_BLOCK_NUMBER || tail.pd_head != INVALID_BLOCK_NUMBER {
                return false;
            }
        }
        let pl = unsafe { &*plan.partlists.add(k) };
        for j in 0..pl.nparts.max(0) as usize {
            let pd = unsafe { &*pl.parts.add(j) };
            let at_wm = (m.hdr.flags & SIFT_SMETA_L2_ONLY) == 0 || pd.level >= 2;
            if !settled && !at_wm {
                continue;
            }
            let mut at = 0u32;
            if !unsafe { sift_f2s_gen_map_find(&gm, pd.part_gen, &mut at) } {
                return false;
            }
            if settled && !unsafe { sift_pg_vis_part_inserts_settled(pl.parts.add(j).cast(), xmin) }
            {
                return false;
            }
            found += 1;
        }
    }
    found == named
}

/// Replaces `sift_f2s_named_rows` (`src/col/f2/scope/cur.c`).
pub(crate) unsafe fn sift_f2s_named_rows(
    plan_ptr: *const CPlanSnapshot,
    m: &SiftScopeMetaC,
) -> u64 {
    let plan = unsafe { &*plan_ptr };
    let mut gm = CGenMap {
        gen_arr: ptr::null_mut(),
        val_arr: ptr::null_mut(),
        mask: 0,
        _pad: 0,
    };
    unsafe { sift_f2s_meta_map(m, &mut gm) };
    let mut rows = 0u64;
    for pl in
        unsafe { sift_pg_base::guard::opt_slice(plan.partlists, plan.npartitions.max(0) as usize) }
    {
        for pd in unsafe { sift_pg_base::guard::opt_slice(pl.parts, pl.nparts.max(0) as usize) } {
            let mut at = 0u32;
            if unsafe { sift_f2s_gen_map_find(&gm, pd.part_gen, &mut at) } {
                rows += pd.nrows;
            }
        }
    }
    rows
}

#[inline]
pub(super) fn cd_att_bit(att: i16) -> u64 {
    if att <= 0 {
        0
    } else {
        1u64 << ((att as u32) & 63)
    }
}

/// Replaces `sift_f2s_read_bloom` (`src/col/f2/scope/cur.c`).
pub(crate) unsafe fn sift_f2s_read_bloom(
    rel: *mut HostRel,
    store_ptr: *const CF2Store,
    sc_ptr: *const CScopeCfgFull,
    layout: *const CScopeLayoutFull,
) -> u64 {
    let sc = unsafe { &*sc_ptr };
    if !sc.owner.is_null() {
        return unsafe {
            sift_pg_w5b_bms_to_bloom(sift_f2s_index_attrs(
                rel.cast(),
                store_ptr.cast(),
                sc_ptr.cast(),
            ))
        };
    }
    let store = unsafe { &*store_ptr };
    let is_tbl = unsafe { sift_pg_store_is_table(store_ptr.cast()) };
    let mut bloom = 0u64;
    for l in 0..store.ncols {
        let reads = if is_tbl {
            l == sc.member_leaf
                || l == sc.time_leaf
                || unsafe { sift_f2s_kept(store_ptr.cast(), sc.spec.cast(), l) }
                || unsafe { sift_f2s_map_reads(store_ptr.cast(), sc_ptr.cast(), l) }
                || unsafe { sift_f2s_list_reads(store_ptr, sc_ptr, l) }
        } else {
            unsafe { sift_f2s_reads_leaf(store_ptr, sc_ptr, layout, l) }
        };
        if reads {
            bloom |= cd_att_bit(unsafe { sift_pg_f2_delta_attnum(store_ptr.cast(), l) });
        }
    }
    bloom
}

/// Replaces `sift_f2s_table_deltas_clear` (`src/col/f2/scope/cur.c`).
pub(crate) unsafe fn sift_f2s_table_deltas_clear(
    rel: *mut HostRel,
    store: *const CF2Store,
    cfg: &CScopeCfgFull,
) -> bool {
    let bloom = unsafe { sift_f2s_read_bloom(rel, store, cfg, ptr::null()) };
    let mut clear = false;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_pg_w5b_deltas_clear_ex(rel, 0, bloom, false, &mut clear, eb)
        })
    };
    clear
}

/// Replaces `sift_f2s_cfg_deltas_clear` (`src/col/f2/scope/cur.c`).
pub(crate) unsafe fn sift_f2s_cfg_deltas_clear(
    rel: *mut HostRel,
    store: *const CF2Store,
    cfg: *const CScopeCfgFull,
    layout: *const CScopeLayoutFull,
    version: u64,
) -> bool {
    let bloom = unsafe { sift_f2s_read_bloom(rel, store, cfg, layout) };
    let mut clear = false;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_pg_w5b_deltas_clear_ex(rel, version, bloom, true, &mut clear, eb)
        })
    };
    clear
}

/// Replaces `sift_f2s_deltas_clear` (`src/col/f2/scope/cur.c`).
pub(crate) unsafe fn sift_f2s_deltas_clear(
    rel: *mut HostRel,
    store: *const CF2Store,
    ord: i32,
    version: u64,
) -> bool {
    let mut plan = ptr::null();
    unsafe { pg_rs_call(rel, |eb| sift_pg_w4_plan_cache_get(rel, &mut plan, eb)) };
    let mut l: CScopeLayoutFull = unsafe { core::mem::zeroed() };
    let layout = if !unsafe { sift_pg_w4_scope_ref(plan, ord) }.is_null()
        && unsafe { sift_f2_scope_layout(rel, ord, &mut l) }
    {
        &raw const l
    } else {
        ptr::null()
    };
    let mut sc: CScopeCfgFull = unsafe { core::mem::zeroed() };
    unsafe {
        sift_f2s_cfg(rel, store.cast(), ord, (&raw mut sc).cast());
        sift_f2s_cfg_deltas_clear(rel, store, &sc, layout, version)
    }
}

/// Replaces `sift_f2s_route_deltas_clear` (`src/col/f2/scope/cur.c`).
pub(crate) unsafe fn sift_f2s_route_deltas_clear(
    rel: *mut HostRel,
    store: *const CF2Store,
    cfg: *const CScopeCfgFull,
    with_time: bool,
    version: u64,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let bloom = sift_pg_w5b_bms_to_bloom(sift_f2s_route_attrs(
            rel.cast(),
            store.cast(),
            cfg.cast(),
            with_time,
        ));
        let mut clear = false;

        pg_rs_call(rel, |eb| {
            sift_pg_w5b_deltas_clear_ex(rel, version, bloom, true, &mut clear, eb)
        });
        clear
    }
}

/// Replaces `sift_f2s_delta_only` (`src/col/f2/scope/cur.c`).
pub(crate) unsafe extern "C" fn sift_f2s_delta_only(
    base: *mut c_void,
    index: *mut HostRel,
    meta: *const SiftScopeMetaC,
    mut plan: *const CPlanSnapshot,
) -> bool {
    Phase::ScopeDeltaOnly.visit();
    let mut store_raw = ptr::null_mut();
    let mut snap = ptr::null_mut();
    unsafe {
        pg_rs_call(base.cast(), |eb| {
            crate::try_status!(sift_pg_f2_store_open(base.cast(), &mut store_raw, eb));
            crate::try_status!(sift_pg_w5b_maint_snap(false, &mut snap, eb));
            sift_pg_w5b_plan_ensure_inputs(base, &mut plan, eb)
        });
    }
    let pl = unsafe { &*plan };
    let mut deltas = false;
    for i in 0..pl.npartitions.max(0) as usize {
        deltas |= unsafe { (*pl.tails.add(i)).has_col_delta };
        let list = unsafe { &*pl.partlists.add(i) };
        for j in 0..list.nparts.max(0) as usize {
            if unsafe { (*list.parts.add(j)).dv_blk } != INVALID_BLOCK_NUMBER {
                return false;
            }
        }
    }
    if !deltas
        || (!meta.is_null() && (snap.is_null() || !unsafe { parts_match(pl, &*meta, snap, true) }))
    {
        return false;
    }
    if meta.is_null() {
        return true;
    }
    let storage = CSiftScopeStorage {
        base,
        summaries: index.cast(),
        summary_gen: 0,
        build: core::ptr::null_mut(),
        publication_cost: 0,
    };
    let mut cfg: CScopeCfgFull = unsafe { core::mem::zeroed() };
    unsafe {
        sift_f2s_storage_cfg(&storage, store_raw.cast(), 0, &mut cfg);
        sift_f2s_cfg_deltas_clear(
            base.cast(),
            store_raw.cast(),
            &cfg,
            ptr::null(),
            pl.manifest_version,
        )
    }
}

#[inline]
pub(super) unsafe fn meta_part_gen(m: *const SiftScopeMetaC) -> u64 {
    let reader = unsafe { (*m).chunk_reader.cast::<CScopeChunkReader>() };
    if reader.is_null() {
        0
    } else {
        unsafe { (*(*reader).part).hdr.part_gen }
    }
}

pub(super) unsafe fn journal_stamps(
    rel: *mut HostRel,
    ord: i32,
    m: *const SiftScopeMetaC,
    stamp: &mut [u8; 48],
) {
    let mut loc = CRelFileLocator::default();
    unsafe {
        sift_pg_rel_locator_copy(rel, &mut loc);
        sift_rs_f2b_watermark_resolve(
            loc,
            meta_part_gen(m),
            (*m).hdr.stamps.as_ptr().cast(),
            crate::scope::store::rt::sift_pg_scope_njournals(
                crate::scope::store::cfg::structs::sift_pg_scope_spec_at(rel, ord).cast(),
            ) as u32,
            stamp.as_mut_ptr(),
        );
    }
}

pub(super) unsafe fn pair_changes(
    rel: *mut HostRel,
    ord: i32,
    m: *const SiftScopeMetaC,
    snap: *mut sift_abi::HostSnap,
    cap: u32,
    keys: *const i64,
    nkeys: u32,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    changed: *mut CConnKeysFull,
) -> i32 {
    let mut stamp = [0u8; 48];
    unsafe { journal_stamps(rel, ord, m, &mut stamp) };
    let tags = !unsafe { sift_pg_w5b_scope_stamp_key_of(rel, ord) };
    let mut why = 0i32;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_pg_w5b_scope_changed(
                rel,
                ord,
                stamp.as_ptr(),
                snap,
                cap,
                if nkeys > 0 && tags { keys } else { ptr::null() },
                nkeys,
                km,
                changed,
                &mut why,
                eb,
            )
        });
    }
    why
}

/// Replaces `sift_f2s_all_pair_edits` (`src/col/f2/scope/cur.c`).
pub(crate) unsafe fn sift_f2s_all_pair_edits(
    p_ptr: *mut CScopeParts,
    out: *mut *mut i64,
    nout: *mut u32,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let p = &*p_ptr;
        let sc = &*p.sc.cast::<CScopeCfgFull>();
        let rel = if !sc.owner.is_null() {
            sc.owner
        } else {
            p.rel.cast()
        };
        let mut ch: CConnKeysFull = core::mem::zeroed();
        if pair_changes(
            rel.cast(),
            sc.ord,
            p.meta,
            p.snap,
            SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS,
            ptr::null(),
            0,
            ptr::null_mut(),
            &mut ch,
        ) != SIFT_CONN_OK
        {
            return false;
        }

        *out = ch.keys;
        *nout = ch.n;
        sift_f2s_mem_translate(p.sc.cast(), out, nout, SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS)
    }
}

/// Replaces `sift_f2s_pair_edits` (`src/col/f2/scope/cur.c`).
pub unsafe extern "C" fn sift_f2s_pair_edits(
    rel: *mut HostRel,
    ord: i32,
    m: *const SiftScopeMetaC,
    snap: *mut sift_abi::HostSnap,
    keys: *const i64,
    nkeys: u32,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    out: *mut *mut i64,
    nout: *mut u32,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *out = ptr::null_mut();
        *nout = 0;

        let mut ch: CConnKeysFull = core::mem::zeroed();
        let why = pair_changes(
            rel,
            ord,
            m,
            snap,
            SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS,
            keys,
            nkeys,
            km,
            &mut ch,
        );
        if why != SIFT_CONN_OK {
            sift_pg_w4_xs_fallback(if why == SIFT_CONN_OVERFLOW {
                c"pair edit limit exceeded".as_ptr()
            } else {
                sift_pg_w5b_conn_why_name(why)
            });
            if why == SIFT_CONN_OVERFLOW {
                pg_rs_call(rel, |eb| sift_pg_w5b_refresh_for_edits(rel, false, eb));
            }

            return false;
        }
        let n = sift_rs_f2b_cur_filter_edits(ch.keys, ch.kept.cast(), ch.n, nkeys);
        if n >= SIFT_SCOPE_DUE_PAIR_EDITS {
            if sift_pg_w5b_rel_is_scope_am(rel)
                && sift_f2s_pair_journals_current(rel, ord, m, snap, false, ptr::null_mut())
            {
                return true;
            }
            pg_rs_call(rel, |eb| sift_pg_w5b_refresh_for_edits(rel, false, eb));
        }
        if n > 0 && sift_pg_pairs_multiset(rel.cast(), sift_pg_scope_spec_at(rel, ord).cast()) {
            return false;
        }

        *out = if n > 0 { ch.keys } else { ptr::null_mut() };
        *nout = n;

        true
    }
}

/// Replaces `sift_f2s_pairs_unchanged` (`src/col/f2/scope/cur.c`).
pub unsafe extern "C" fn sift_f2s_pairs_unchanged(
    rel: *mut HostRel,
    ord: i32,
    m: *const SiftScopeMetaC,
    snap: *mut sift_abi::HostSnap,
) -> bool {
    let (mut none, mut n) = (ptr::null_mut::<i64>(), 0u32);
    unsafe {
        sift_f2s_pair_edits(
            rel,
            ord,
            m,
            snap,
            ptr::null(),
            0,
            ptr::null_mut(),
            &mut none,
            &mut n,
        ) && n == 0
    }
}

/// Replaces `sift_f2s_pairs_unchanged_stamps` (`src/col/f2/scope/cur.c`).
pub unsafe fn sift_f2s_pairs_unchanged_stamps(
    rel: *mut HostRel,
    ord: i32,
    stamps: *const u8,
    summary_gen: u64,
    snap: *mut sift_abi::HostSnap,
) -> bool {
    let mut loc = CRelFileLocator::default();
    let mut stamp = [0u8; 48];
    let mut ch: CConnKeysFull = unsafe { core::mem::zeroed() };
    let mut why = 0i32;
    unsafe {
        sift_pg_rel_locator_copy(rel, &mut loc);
        sift_rs_f2b_watermark_resolve(
            loc,
            summary_gen,
            stamps,
            crate::scope::store::rt::sift_pg_scope_njournals(
                crate::scope::store::cfg::structs::sift_pg_scope_spec_at(rel, ord).cast(),
            ) as u32,
            stamp.as_mut_ptr(),
        );
        pg_rs_call(rel, |eb| {
            sift_pg_w5b_scope_changed(
                rel,
                ord,
                stamp.as_ptr(),
                snap,
                SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS,
                ptr::null(),
                0,
                ptr::null_mut(),
                &mut ch,
                &mut why,
                eb,
            )
        });
    }
    why == SIFT_CONN_OK && ch.n == 0
}

pub(super) unsafe fn set_fb(
    fb: *mut *const c_char,
    reason: &'static core::ffi::CStr,
) -> *mut SiftScopePairMapC {
    if !fb.is_null() {
        unsafe { *fb = reason.as_ptr() };
    }
    #[cfg(feature = "testing")]
    debug1_str(&format!(
        "scope pair edit fallback: reason={}",
        reason.to_string_lossy()
    ));
    ptr::null_mut()
}

/// Replaces `sift_f2s_changed_pairs_open` (`src/col/f2/scope/cur.c`).
pub(crate) unsafe fn sift_f2s_changed_pairs_open(
    owner: *mut c_void,
    heap: *mut HostRel,
    ord: i32,
    old_ptr: *const SiftScopeMetaC,
    snap: *mut sift_abi::HostSnap,
    ch_ptr: *mut CConnKeysFull,
    allow_write: bool,
    fb: *mut *const c_char,
) -> *mut SiftScopePairMapC {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if !fb.is_null() {
            *fb = ptr::null();
        }
        let ch = &mut *ch_ptr;
        if ch.n == 0 {
            return ptr::null_mut();
        }
        let old = &*old_ptr;
        if old.pair_ckpt_v2.len == 0 && old.member_keys.len == 0 {
            return set_fb(fb, c"missing_pair_checkpoint");
        }
        if (old.hdr.flags & SIFT_SMETA_MULTISET) != 0 && !sift_scope_member_keys_exact(old_ptr) {
            return set_fb(fb, c"multiset_inexact_ckpt");
        }
        let spec = sift_pg_scope_spec_at(owner.cast(), ord);
        let mut cfg: CScopeCfgFull = core::mem::zeroed();
        cfg.owner = owner;
        cfg.spec = spec;
        let mut p: CScopeParts = core::mem::zeroed();
        p.sc = (&raw const cfg).cast();
        p.snap = snap;
        p.heap = heap;
        p.km = sift_f2s_key_map(heap, owner.cast(), spec.cast(), allow_write);
        let (mut codes, mut ncodes) = (ptr::null_mut::<i64>(), 0u32);
        if (old.hdr.flags & SIFT_SMETA_CODED_MEM) != 0 {
            let mut words = vec![0i64; ch.n as usize];
            ptr::copy_nonoverlapping(ch.keys, words.as_mut_ptr(), ch.n as usize);
            let nwords = sift_f2s_sorted_members(words.as_mut_ptr(), ch.n);
            let cap = sift_pg_w5b_maint_mem_cap();
            cfg.mem = sift_f2s_mem_open(
                heap,
                owner.cast(),
                ptr::null_mut(),
                (&raw mut cfg).cast(),
                false,
            )
            .cast();
            if cfg.mem.is_null() || sift_f2s_mem_map(cfg.mem.cast()).is_null() {
                return set_fb(fb, c"coded_member_no_store");
            }
            let mut all_stored = false;
            if !sift_f2s_mem_translate_stored(
                (&raw const cfg).cast(),
                words.as_ptr(),
                nwords,
                &mut codes,
                &mut ncodes,
                cap,
                &mut all_stored,
            ) {
                return set_fb(fb, c"coded_member_limit");
            }
            if !all_stored {
                sift_pg_base::guard::free_opt(codes);
                return set_fb(fb, c"coded_member_unmapped");
            }
            p.pair_changed = codes;
            p.npair_changed = ncodes;
        } else {
            ch.n = sift_f2s_sorted_members(ch.keys, ch.n);
            p.pair_changed = ch.keys;
            p.npair_changed = ch.n;
        }
        let edits = sift_f2s_probe_edited(&mut p);
        if edits.is_null() {
            sift_pg_base::guard::free_opt(codes);
            return set_fb(fb, c"no_probe_index");
        }
        if !codes.is_null() {
            sift_host_free(ch.keys);
            ch.keys = codes;
            ch.n = ncodes;
        }
        let mut dirty = ptr::null_mut();
        if sift_scope_dirty_fast(old_ptr, edits, ch.keys, ch.n, &mut dirty) == 0 {
            ch.n = 0;
        }
        edits
    }
}

/// Replaces `sift_f2s_changed_pairs` (`src/col/f2/scope/cur.c`).
pub(crate) unsafe fn sift_f2s_changed_pairs(
    owner: *mut c_void,
    ord: i32,
    old: *const SiftScopeMetaC,
    snap: *mut sift_abi::HostSnap,
    changed: *mut CConnKeysFull,
    allow_write: bool,
    fb: *mut *const c_char,
) -> *mut SiftScopePairMapC {
    if unsafe { (*changed).n } == 0 {
        if !fb.is_null() {
            unsafe { *fb = ptr::null() };
        }
        return ptr::null_mut();
    }
    let mut heap = ptr::null_mut();
    unsafe {
        pg_rs_call(owner.cast(), |eb| {
            sift_pg_w4_table_open_fact(owner.cast(), &mut heap, eb)
        })
    };
    let edits = unsafe {
        sift_f2s_changed_pairs_open(owner, heap, ord, old, snap, changed, allow_write, fb)
    };
    unsafe { sift_pg_w4_table_close_nolock(heap) };
    edits
}
