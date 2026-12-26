//! Rust implementations of Vac & Drop PG leaves and SQL entrypoint logic
//! replacing ~450 LOC of `src/host_pg/f2_vac_pg.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
#[cfg(feature = "testing")]
use core::mem::zeroed;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::f2_derived_compact_ffi::compact::SiftDropResult;
use crate::f2_fsm_manifest_ffi::mf_io::CSiftManifestEdit;
use crate::f2_storage::col_delta::run_pg_out;
use crate::f2d_storage_ffi::abi::CExtent;
#[cfg(feature = "testing")]
use crate::f2d_storage_ffi::abi_structs::CSiftManifestRead;
use crate::f2d_storage_ffi::abi_structs::{CSiftF2Store, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2d_storage_ffi::compact_core_ffi::pg_try::pg_try;
#[cfg(feature = "testing")]
use crate::f2d_storage_ffi::compact_core_ffi::vac_maint_api::{
    CSiftMaintClaim, SIFT_MK_COMPACT_L2, SIFT_MK_COMPACT_PART, SIFT_TIER_P2,
};
use crate::r3_f2_pc_ffi::tier_policy_ffi::{
    CSiftTierPolicy, CSiftTtlPolicy, ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INVALID_PARAM,
    ERRCODE_NOT_NULL, ERRCODE_WRONG_OBJECT_TYPE, PG_ERROR, pg_ereport,
};

use crate::f2::storage::abi::consts::SIFT_FORMAT2_MAJOR;

#[repr(C)]
#[derive(Copy, Clone)]
struct CHostOpsReclaim {
    _hdr: [u8; 24],
    _build_col_map: *const c_void,
    reclaim_dead_blobs: Option<
        unsafe extern "C" fn(*mut c_void, *const c_void, *const c_void, *const u64, *mut c_void),
    >,
}

unsafe extern "C" {

    pub(crate) fn sift_f2_pg_check_interrupts_try(err: *mut SiftErrBuf) -> sift_abi::SiftStatus;

}

#[inline]
unsafe fn sift_f2st_phase_visit(which: c_int) {
    unsafe { crate::f2::storage::abi::sift_f2st_phase_visit(which) };
}

#[inline]
unsafe fn sift_col_meta_read(rel: *mut c_void) -> SiftColMetaPageData {
    unsafe { crate::f2::storage::root::rel::meta_ops::sift_col_meta_read(rel) }
}

#[inline]
unsafe fn sift_derived_request_for_base(rel: *mut c_void) {
    unsafe { crate::f2::preagg::pdl_pg::derived_am::sift_derived_request_for_base(rel) };
}
use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::{
    sift_vac_drop_clock_horizon, sift_vac_rel_close_nolock,
};
use crate::r3_f2_pc_ffi::tier_policy_ffi::{CTierPgOp, sift_tier_pg_info, sift_tier_pg_op_try};

pub(crate) unsafe fn sift_f2v_check_interrupts() {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { sift_f2_pg_check_interrupts_try(&mut eb) };
}

pub(crate) unsafe fn sift_f2v_visit(tag: c_int) {
    unsafe { sift_f2st_phase_visit(10 + tag) };
}

#[inline]
pub(crate) unsafe fn sift_f2v_drop_store_has_reclaim(store: *const CSiftF2Store) -> bool {
    unsafe {
        (*(*store).host.cast::<CHostOpsReclaim>())
            .reclaim_dead_blobs
            .is_some()
    }
}

pub(crate) unsafe fn sift_f2v_drop_reclaim_granule<T>(
    rel: *mut c_void,
    store: *mut CSiftF2Store,
    gb: *mut c_void,
    v: *mut T,
) {
    unsafe {
        let gbr = &*gb.cast::<crate::f2_storage::store::types_scan::CSiftF2GranuleBuf>();
        let nwords = usize::from(gbr.nrows).div_ceil(64).max(1);
        let cur = crate::f2_storage::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut());
        if let Ok(p) = crate::r3_f2_pc_ffi::pg_alloc_in(cur, nwords * size_of::<u64>(), false) {
            ptr::write_bytes(p, 0xFF, nwords * size_of::<u64>());
            if let Some(f) = (*(*store).host.cast::<CHostOpsReclaim>()).reclaim_dead_blobs {
                f(
                    rel,
                    store.cast(),
                    (&raw const gbr.view).cast(),
                    p.cast(),
                    v.cast(),
                );
            }
            crate::c_host::sift_host_free(p.cast());
        }
    }
}

pub(crate) unsafe fn sift_f2v_drop_read_anchor(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    out: *mut u8,
) {
    unsafe {
        let a = crate::f2_fsm_manifest_ffi::mf_rt_aux::sift_manifest_read_col_delta(rel, e.cast());
        ptr::copy_nonoverlapping((&raw const a).cast::<u8>(), out, size_of_val(&a));
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2v_drop_commit_manifest(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    drop_gens: *const u64,
    ndrop: c_int,
    upd: *const CSiftPartDesc,
    nupd: c_int,
    rel_ext: *const CExtent,
    nrel: c_int,
) {
    let ed = CSiftManifestEdit {
        part_id,
        key_lo,
        drop_gens,
        ndrop,
        update_parts: upd.cast(),
        nupdate: nupd,
        release: rel_ext.cast(),
        nrelease: nrel,
        ..Default::default()
    };
    unsafe {
        let _ = crate::f2_fsm_manifest_ffi::mf_rt_write::sift_manifest_commit(rel, &ed);
    }
}

pub(crate) unsafe fn sift_f2v_meta_version(rel: *mut c_void) -> u64 {
    unsafe { sift_col_meta_read(rel).manifest_version }
}

pub(crate) unsafe fn sift_f2v_meta_read<T>(rel: *mut c_void, out: *mut T) {
    unsafe {
        let m = sift_col_meta_read(rel);
        ptr::copy_nonoverlapping(
            (&raw const m).cast::<u8>(),
            out.cast::<u8>(),
            size_of::<SiftColMetaPageData>(),
        );
    }
}

pub(crate) unsafe fn sift_f2v_meta_compat_flags(rel: *mut c_void) -> u64 {
    unsafe { sift_col_meta_read(rel).common.compat_flags }
}

pub(crate) unsafe fn sift_f2v_read_col_delta_anchor(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    npages_out: *mut u32,
    flags_out: *mut u16,
    head_out: *mut u32,
) {
    unsafe {
        let a = crate::f2_fsm_manifest_ffi::mf_rt_aux::sift_manifest_read_col_delta(rel, e.cast());
        *npages_out = u32::from(a.npages);
        *flags_out = a.flags;
        *head_out = a.delta_head_blkno;
    }
}

pub(crate) unsafe fn sift_f2v_has_tier_or_ttl(rel: *mut c_void) -> bool {
    unsafe {
        let mut tier = CSiftTierPolicy::default();
        let mut ttl = CSiftTtlPolicy::default();
        crate::r3_f2_pc_ffi::tier_policy_ffi::sift_tier_policy_of(rel, &mut tier)
            || crate::r3_f2_pc_ffi::tier_policy_ffi::sift_ttl_policy_of(rel, &mut ttl)
    }
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_f2v_plan_cache_dir(rel: *mut c_void) -> CSiftManifestRead {
    unsafe { crate::f2d_storage_ffi::f2_cache_ffi::sift_plan_cache_directory(rel) }
}

/// Rust implementation of `sift.drop_parts_before()` SQL entrypoint.
///
/// # Safety
/// Called from the thin `PG_FUNCTION_INFO_V1` trampoline in `f2_store_tier_pg_b.c`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_drop_parts_before(
    relid: u32,
    cutoff: i64,
    col: *const c_char,
    out: *mut SiftDropResult,
) {
    run_pg_out(ptr::null_mut(), (), || {
        let mut eb = SiftErrBuf::zeroed();
        let mut p_op = CTierPgOp {
            n0: 3,
            s0: c"sift.drop_parts_before()".as_ptr(),
            ..Default::default()
        };
        let st = unsafe { sift_tier_pg_op_try(22, &mut p_op, &mut eb) };
        if st != sift_abi::SiftStatus::Ok {
            return Err(crate::f2d_storage_ffi::err_from_buf(st, &eb));
        }
        if cutoff == i64::MIN || cutoff == i64::MAX {
            return pg_ereport(
                PG_ERROR,
                ERRCODE_INVALID_PARAM,
                "cutoff must be a finite timestamp",
                None,
            );
        }
        let mut o_op = CTierPgOp {
            n0: 0,
            n2: 8, // AccessExclusiveLock
            u0: u64::from(relid),
            u1: 24, // SIFT_RETENTION_ACL
            s0: c"sift.drop_parts_before()".as_ptr(),
            ..Default::default()
        };
        let st = unsafe { sift_tier_pg_op_try(22, &mut o_op, &mut eb) };
        if st != sift_abi::SiftStatus::Ok {
            return Err(crate::f2d_storage_ffi::err_from_buf(st, &eb));
        }
        let rel = o_op.rel;
        let major = o_op.n1;
        let mut ri = CTierPgOp {
            rel,
            ..Default::default()
        };
        unsafe { sift_tier_pg_info(1, &mut ri) };
        let relname = ri.s0;
        let is_idx = ri.b0;
        let is_tbl = ri.b2;
        let rname = if relname.is_null() {
            ""
        } else {
            unsafe { CStr::from_ptr(relname) }.to_str().unwrap_or("")
        };
        if is_idx {
            return pg_ereport(
                PG_ERROR,
                ERRCODE_FEATURE_NOT_SUPPORTED,
                &format!(
                    "\"{rname}\" is an index: dropping its parts would leave it without rows its table keeps"
                ),
                Some(
                    "Run sift.drop_parts_before on the sift_table, or delete the old rows of the heap table and let the index follow.",
                ),
            );
        }
        if !is_tbl {
            return pg_ereport(
                PG_ERROR,
                ERRCODE_WRONG_OBJECT_TYPE,
                &format!("\"{rname}\" is not a sift_table"),
                None,
            );
        }
        if major != SIFT_FORMAT2_MAJOR {
            return pg_ereport(
                PG_ERROR,
                ERRCODE_FEATURE_NOT_SUPPORTED,
                &format!(
                    "\"{rname}\" is a Format 1 sift_table: dropping its parts needs Format 2.0"
                ),
                Some(&format!("Run sift.upgrade_table(\"{rname}\").")),
            );
        }
        let in_pub = unsafe {
            pg_try(move || crate::flip4_table_f2::tbl_wal::sift_tbl_check_publication(rel))?
        };
        if in_pub {
            return pg_ereport(
                PG_ERROR,
                ERRCODE_FEATURE_NOT_SUPPORTED,
                &format!(
                    "\"{rname}\" is in a logical publication: its subscribers would keep the rows of the dropped parts"
                ),
                Some(
                    "Remove the table from logical publications or use DELETE to replicate row deletions.",
                ),
            );
        }
        let store = unsafe { pg_try(move || crate::f2_storage::store::sift_f2_store_open(rel))? };
        let mut name_ptr = col;
        if name_ptr.is_null() {
            let mut ttl = CSiftTtlPolicy::default();
            let ttl_p = &raw mut ttl;
            let has_ttl = unsafe {
                pg_try(move || {
                    crate::r3_f2_pc_ffi::tier_policy_ffi::sift_ttl_policy_of(rel, ttl_p)
                })?
            };
            if has_ttl {
                name_ptr = ttl.col;
            }
        }
        let leaf0 = unsafe { (*store).spec.time_cols[0] - 1 };
        if name_ptr.is_null() && leaf0 < 0 {
            return pg_ereport(
                PG_ERROR,
                ERRCODE_FEATURE_NOT_SUPPORTED,
                &format!("\"{rname}\" has no date or timestamp column to age its parts by"),
                Some(
                    "Declare a NOT NULL date or timestamp column, or name one of the time columns of the table.",
                ),
            );
        }
        let resolved_name: *const c_char = if !name_ptr.is_null() {
            name_ptr
        } else {
            let att0 = unsafe { *(*store).leaf_attno.add(leaf0 as usize) };
            let mut ni = CTierPgOp {
                rel,
                n0: c_int::from(att0),
                ..Default::default()
            };
            unsafe { sift_tier_pg_info(2, &mut ni) };
            ni.s0
        };
        let mut col_op = CTierPgOp {
            rel,
            s0: resolved_name,
            ..Default::default()
        };
        let st2 = unsafe { sift_tier_pg_op_try(24, &mut col_op, &mut eb) };
        if st2 != sift_abi::SiftStatus::Ok {
            return Err(crate::f2d_storage_ffi::err_from_buf(st2, &eb));
        }
        let attno = col_op.n0 as i16;
        let notnull = col_op.b0;
        let quoted = col_op.s1;
        let mut clock: i64 = 0;
        let mut horizon: u64 = 0;
        let slot = unsafe {
            pg_try(move || {
                crate::r3_f2_pc_ffi::tier_policy_ffi::sift_tier_time_slot(rel, store, resolved_name)
            })?
        };
        let cname = if resolved_name.is_null() {
            ""
        } else {
            unsafe { CStr::from_ptr(resolved_name) }
                .to_str()
                .unwrap_or("")
        };
        if attno == 0 || slot < 0 {
            return pg_ereport(
                PG_ERROR,
                ERRCODE_INVALID_PARAM,
                &format!("\"{cname}\" is not a time column of \"{rname}\""),
                Some(
                    "The retention runs on one of the first date or timestamp columns of the table (those of key_order first).",
                ),
            );
        }
        if !notnull {
            let qn = if quoted.is_null() {
                cname
            } else {
                unsafe { CStr::from_ptr(quoted) }.to_str().unwrap_or(cname)
            };
            return pg_ereport(
                PG_ERROR,
                ERRCODE_NOT_NULL,
                &format!("column \"{cname}\" of \"{rname}\" allows NULL"),
                Some(&format!(
                    "A row without a time would be dropped with the part it is in: ALTER TABLE ... ALTER COLUMN {qn} SET NOT NULL."
                )),
            );
        }
        let st3 = unsafe {
            sift_vac_drop_clock_horizon(rel, store, slot, cutoff, &mut clock, &mut horizon, &mut eb)
        };
        if st3 != sift_abi::SiftStatus::Ok {
            return Err(crate::f2d_storage_ffi::err_from_buf(st3, &eb));
        }
        let unit = unsafe { (*store).time_unit[slot as usize] };
        let cut = crate::f2_derived_compact_ffi::compact::sift_drop_cutoff_units(clock, unit);
        let r = unsafe {
            pg_try(move || {
                let res =
                    super::drop_api::sift_f2_drop_parts_before_rs(rel, store, slot, cut, horizon);
                if res.parts_dropped > 0 {
                    sift_derived_request_for_base(rel);
                }
                sift_vac_rel_close_nolock(rel);
                res
            })?
        };
        unsafe { *out = r };
        Ok(())
    });
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_transform_log_stats(
    relid: u32,
    reset: bool,
    out_buf: *mut c_char,
    cap: usize,
) {
    run_pg_out(ptr::null_mut(), (), || {
        let (mut r, mut h, mut w, mut s) = (0u64, 0u64, 0u64, 0u64);
        unsafe {
            super::xform_rcache_api::sift_xform_test_stats_take(
                false, &mut r, &mut h, &mut w, &mut s,
            )
        };
        let mut ndir: i64 = -1;
        if relid != 0 {
            let mut mop = crate::f2_storage::store::types::CStorePgOp {
                u0: u64::from(relid),
                n0: 0,
                ..Default::default()
            };
            crate::f2_storage::store::types::store_op_c(0, &mut mop)?;
            let rel = mop.p0;
            let mut rv: crate::f2d_storage_ffi::xform_root_cache_ffi::CSiftTransformRootView =
                unsafe { zeroed() };
            let rvp = &raw mut rv;
            let ok = unsafe {
                pg_try(move || super::xform_rcache_api::sift_transform_read_root(rel, rvp))
            };
            let got = match ok {
                Ok(v) => v,
                Err(e) => {
                    let mut cl = crate::f2_storage::store::types::CStorePgOp {
                        p0: rel,
                        n0: 1,
                        ..Default::default()
                    };
                    let _ = crate::f2_storage::store::types::store_op_c(1, &mut cl);
                    return Err(e);
                }
            };
            ndir = if got { i64::from(rv.dir_hdr.ndir) } else { 0 };
            unsafe { super::xform_rcache_api::sift_transform_root_free(rvp) };
            let mut cl = crate::f2_storage::store::types::CStorePgOp {
                p0: rel,
                n0: 1,
                ..Default::default()
            };
            let _ = crate::f2_storage::store::types::store_op_c(1, &mut cl);
            super::xform_rcache_api::sift_xform_test_stats_restore(r, h);
        }
        if reset {
            unsafe {
                super::xform_rcache_api::sift_xform_test_stats_take(
                    true, &mut r, &mut h, &mut w, &mut s,
                )
            };
        }
        let text = format!("{r}|{h}|{w}|{s}|{ndir}");
        let bytes = text.as_bytes();
        let n = bytes.len().min(cap.saturating_sub(1));
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf.cast::<u8>(), n);
            *out_buf.add(n) = 0;
        }
        Ok(())
    });
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_f2_policy(
    rel: *mut c_void,
    relid: u32,
    kind: c_int,
    rescan: bool,
) -> c_int {
    const SIFT_MK_TAIL_SHRINK: c_int = 8;
    run_pg_out(rel, 0, || unsafe {
        pg_try(move || {
            if kind == SIFT_MK_TAIL_SHRINK {
                c_int::from(super::f2cv_op::sift_f2v_tail_tier(rel) >= 0)
            } else {
                if rescan {
                    super::vac_maint_api::sift_f2_rescan_rel(rel);
                }
                crate::f2d_storage_ffi::vac_req_seal_ffi::sift_f2_vac_asked(relid, kind)
            }
        })
    })
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_f2_claim_route(
    rel: *mut c_void,
    db: u32,
    relid: u32,
    kind: c_int,
    part_id: u64,
    key_lo: *const u8,
    out3: *mut i64,
) {
    unsafe extern "C" {
        static sift_test_manifest_full_reads: u64;
    }
    run_pg_out(rel, (), || {
        let mut claim: CSiftMaintClaim = unsafe { zeroed() };
        claim.db = db;
        claim.rel = relid;
        claim.kind = kind;
        claim.tier = 1; // SIFT_TIER_P1
        claim.part_id = part_id;
        unsafe { ptr::copy_nonoverlapping(key_lo, claim.part_key.as_mut_ptr(), 40) };
        let full = unsafe { sift_test_manifest_full_reads };
        super::f2cv_op::CLAIM_ROUTE_VISITS.with(|c| c.set(0));
        let cp = &raw const claim;
        let res = unsafe { pg_try(move || super::vac_maint_api::sift_f2_maint_step(rel, cp)) };
        let vis = super::f2cv_op::CLAIM_ROUTE_VISITS.with(|c| c.replace(u64::MAX));
        let step = res?;
        unsafe {
            *out3.add(0) = i64::from(step);
            *out3.add(1) = (sift_test_manifest_full_reads - full) as i64;
            *out3.add(2) = vis as i64;
        }
        Ok(())
    });
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_f2_compact_step(
    rel: *mut c_void,
    db: u32,
    relid: u32,
    part_id: u64,
    tier: c_int,
) -> *const c_char {
    const NAMES: [&CStr; 6] = [c"done", c"more", c"busy", c"deferred", c"failed", c"gone"];
    run_pg_out(rel, c"failed".as_ptr(), || {
        let mut claim: CSiftMaintClaim = unsafe { zeroed() };
        claim.db = db;
        claim.rel = relid;
        claim.tier = tier;
        claim.part_id = part_id;
        let cp = &raw mut claim;
        let step = unsafe {
            pg_try(move || {
                let sub = super::vac_maint_api::sift_f2v_has_sub_l2_parts(rel, cp);
                (*cp).kind = if sub && tier < SIFT_TIER_P2 {
                    SIFT_MK_COMPACT_PART
                } else {
                    SIFT_MK_COMPACT_L2
                };
                super::vac_maint_api::sift_f2_maint_step(rel, cp.cast_const())
            })?
        };
        let idx = (step as usize).min(NAMES.len() - 1);
        Ok(NAMES[idx].as_ptr())
    })
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_f2_maint_enqueue_part(
    rel: *mut c_void,
    db: u32,
    relid: u32,
    kind: c_int,
    part_id: u64,
    key_lo: *const u8,
    tier: c_int,
) -> *const c_char {
    run_pg_out(rel, ptr::null(), || {
        if part_id == 0 || !matches!(kind, 1 | 2 | 3 | 11 | 13) {
            pg_ereport(
                PG_ERROR,
                ERRCODE_INVALID_PARAM,
                &format!("kind {kind} does not run on one partition"),
                None,
            )?;
            return Ok(ptr::null());
        }
        let mut e: CSiftPartitionEntry = unsafe { zeroed() };
        let ep = &raw mut e;
        let found = unsafe {
            pg_try(move || {
                crate::f2_fsm_manifest_ffi::mf_rt_read::sift_manifest_find_entry(
                    rel,
                    part_id,
                    key_lo,
                    ep.cast(),
                )
            })?
        };
        if !found {
            let mut ri = CTierPgOp {
                rel,
                ..Default::default()
            };
            unsafe { sift_tier_pg_info(1, &mut ri) };
            let rname = if ri.s0.is_null() {
                ""
            } else {
                unsafe { CStr::from_ptr(ri.s0) }.to_str().unwrap_or("")
            };
            pg_ereport(
                PG_ERROR,
                ERRCODE_INVALID_PARAM,
                &format!(
                    "the key leads to partition {} of \"{rname}\", not {part_id}",
                    e.part_id
                ),
                None,
            )?;
            return Ok(ptr::null());
        }
        let mut req: crate::tbc_rest_ffi::maint_types::CMaintReq = unsafe { zeroed() };
        req.db = db;
        req.rel = relid;
        req.kind = kind as u32;
        req.tier = tier;
        req.part_id = part_id;
        unsafe { ptr::copy_nonoverlapping(key_lo, (&raw mut req.part_key).cast::<u8>(), 40) };
        let rp = &raw const req;
        let enq = unsafe {
            pg_try(move || {
                sift_vac_rel_close_nolock(rel);
                crate::maint_pg_ffi::runtime::sift_maint_enqueue_here(rp)
            })?
        };
        Ok(crate::r3_core_ffi::core_test::maint::sift_maint_enq_name(
            enq,
        ))
    })
}
