use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::col_delta::run_pg_out;
use crate::f2::storage::compact::runner::f2cv_vac_op::sift_vac_rel_close_nolock;
use crate::f2::storage::compact::runner::vac::maint_api::{
    CSiftMaintClaim, SIFT_MK_COMPACT_L2, SIFT_MK_COMPACT_PART, SIFT_TIER_P2,
};
use crate::f2::storage::tier::policy::{
    CTierPgOp, PG_ERROR, POLICY_INVALID_PARAMETER, pg_ereport, sift_tier_pg_info,
};
use crate::storage::compact::runner::pg_try::pg_try;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::HostRel;
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_rs_test_transform_log_stats(
    relid: u32,
    reset: bool,
    out_buf: *mut c_char,
    cap: usize,
) {
    run_pg_out(ptr::null_mut(), (), || {
        let (mut r, mut h, mut w, mut s) = (0u64, 0u64, 0u64, 0u64);
        crate::storage::compact::runner::xform_rcache_api::sift_xform_test_stats_take(
            false, &mut r, &mut h, &mut w, &mut s,
        );
        let mut ndir: i64 = -1;
        if relid != 0 {
            let rel = crate::f2::storage::store::pg::pg_open_rel(relid)?;
            let mut rv: crate::f2::storage::compact::xform::root_cache::CSiftTransformRootView =
                sift_pg_base::zero::FromZeros::new_zeroed();
            let rvp = &raw mut rv;
            let ok = unsafe {
                pg_try(move || {
                    crate::storage::compact::runner::xform_rcache_api::sift_transform_read_root(
                        rel.cast(),
                        rvp,
                    )
                })
            };
            let got = match ok {
                Ok(v) => v,
                Err(e) => {
                    crate::f2::storage::store::pg::pg_close_rel(rel.cast(), true);
                    return Err(e);
                }
            };
            ndir = if got { i64::from(rv.dir_hdr.ndir) } else { 0 };
            unsafe {
                crate::storage::compact::runner::xform_rcache_api::sift_transform_root_free(rvp)
            };
            crate::f2::storage::store::pg::pg_close_rel(rel.cast(), true);
            crate::storage::compact::runner::xform_rcache_api::sift_xform_test_stats_restore(r, h);
        }
        if reset {
            crate::storage::compact::runner::xform_rcache_api::sift_xform_test_stats_take(
                true, &mut r, &mut h, &mut w, &mut s,
            );
        }
        let text = format!("{r}|{h}|{w}|{s}|{ndir}");
        let bytes = text.as_bytes();
        let n = bytes.len().min(cap.saturating_sub(1));
        unsafe {
            sift_pg_base::guard::copy_opt(bytes.as_ptr(), out_buf.cast::<u8>(), n);
            *out_buf.add(n) = 0;
        }
        Ok(())
    });
}
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_rs_test_f2_policy(
    rel: *mut HostRel,
    relid: u32,
    kind: c_int,
    rescan: bool,
) -> c_int {
    use crate::f2::consts::SIFT_MK_TAIL_SHRINK;
    run_pg_out(rel, 0, || unsafe {
        pg_try(move || {
            if kind == SIFT_MK_TAIL_SHRINK {
                c_int::from(crate::storage::compact::runner::f2cv_op::sift_f2v_tail_tier(rel) >= 0)
            } else {
                if rescan {
                    crate::storage::compact::runner::vac::maint_api::sift_f2_rescan_rel(rel);
                }
                crate::f2::storage::compact::vac_req_seal::sift_f2_vac_asked(relid, kind)
            }
        })
    })
}
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_rs_test_f2_claim_route(
    rel: *mut HostRel,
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
        let mut claim: CSiftMaintClaim = sift_pg_base::zero::FromZeros::new_zeroed();
        claim.db = db;
        claim.rel = relid;
        claim.kind = kind;
        claim.tier = 1; // SIFT_TIER_P1
        claim.part_id = part_id;
        unsafe { sift_pg_base::guard::copy_opt(key_lo, claim.part_key.as_mut_ptr(), 40) };
        let full = unsafe { sift_test_manifest_full_reads };
        crate::storage::compact::runner::f2cv_op::CLAIM_ROUTE_VISITS.with(|c| c.set(0));
        let cp = &raw const claim;
        let res = unsafe {
            pg_try(move || {
                crate::storage::compact::runner::vac::maint_api::sift_f2_maint_step(rel, cp)
            })
        };
        let vis = crate::storage::compact::runner::f2cv_op::CLAIM_ROUTE_VISITS
            .with(|c| c.replace(u64::MAX));
        let step = res?;
        unsafe {
            *out3 = i64::from(step);
            *out3.add(1) = (sift_test_manifest_full_reads - full) as i64;
            *out3.add(2) = vis as i64;
        }
        Ok(())
    });
}
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_rs_test_f2_compact_step(
    rel: *mut HostRel,
    db: u32,
    relid: u32,
    part_id: u64,
    tier: c_int,
) -> *const c_char {
    const STEP_NAMES: [&CStr; 6] = [c"done", c"more", c"busy", c"deferred", c"failed", c"gone"];
    run_pg_out(rel, c"failed".as_ptr(), || {
        let mut claim: CSiftMaintClaim = sift_pg_base::zero::FromZeros::new_zeroed();
        claim.db = db;
        claim.rel = relid;
        claim.tier = tier;
        claim.part_id = part_id;
        let cp = &raw mut claim;
        let step = unsafe {
            pg_try(move || {
                let sub =
                    crate::storage::compact::runner::vac::maint_api::sift_f2v_has_sub_l2_parts(
                        rel, cp,
                    );
                (*cp).kind = if sub && tier < SIFT_TIER_P2 {
                    SIFT_MK_COMPACT_PART
                } else {
                    SIFT_MK_COMPACT_L2
                };
                crate::storage::compact::runner::vac::maint_api::sift_f2_maint_step(
                    rel,
                    cp.cast_const(),
                )
            })?
        };
        let idx = (step as usize).min(STEP_NAMES.len() - 1);
        Ok(STEP_NAMES[idx].as_ptr())
    })
}
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_rs_test_f2_maint_enqueue_part(
    rel: *mut HostRel,
    db: u32,
    relid: u32,
    kind: c_int,
    part_id: u64,
    key_lo: *const u8,
    tier: c_int,
) -> *const c_char {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        run_pg_out(rel, ptr::null(), || {
            if part_id == 0 || !matches!(kind, 1 | 2 | 3 | 11 | 13) {
                pg_ereport(
                    PG_ERROR,
                    POLICY_INVALID_PARAMETER,
                    &format!("kind {kind} does not run on one partition"),
                    None,
                )?;
                return Ok(ptr::null());
            }
            let mut e: CSiftPartitionEntry = sift_pg_base::zero::FromZeros::new_zeroed();
            let ep = &raw mut e;
            let found = pg_try(move || {
                crate::f2::manifest::mf::rt_read::sift_manifest_find_entry(
                    rel,
                    part_id,
                    key_lo,
                    ep.cast(),
                )
            })?;
            if !found {
                let mut ri = CTierPgOp {
                    rel,
                    ..Default::default()
                };
                sift_tier_pg_info(1, &mut ri);
                let rname = if ri.s0.is_null() {
                    ""
                } else {
                    CStr::from_ptr(ri.s0).to_str().unwrap_or("")
                };
                pg_ereport(
                    PG_ERROR,
                    POLICY_INVALID_PARAMETER,
                    &format!(
                        "the key leads to partition {} of \"{rname}\", not {part_id}",
                        e.part_id
                    ),
                    None,
                )?;
                return Ok(ptr::null());
            }
            let mut req: crate::host::CMaintReq = sift_pg_base::zero::FromZeros::new_zeroed();
            req.db = db;
            req.rel = relid;
            req.kind = kind as u32;
            req.tier = tier;
            req.part_id = part_id;
            sift_pg_base::guard::copy_opt(key_lo, (&raw mut req.part_key).cast::<u8>(), 40);
            let rp = &raw const req;
            let enq = pg_try(move || {
                sift_vac_rel_close_nolock(rel);
                crate::host::sift_maint_enqueue_here(rp)
            })?;
            Ok(crate::host::sift_maint_enq_name(enq))
        })
    }
}
