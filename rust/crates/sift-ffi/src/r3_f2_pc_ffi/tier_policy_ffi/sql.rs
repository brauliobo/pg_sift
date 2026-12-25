//! SQL admin functions & SIFT_TESTING helpers for object storage tiering and TTL
//! (replaces `src/host_pg/f2_tier_pg_sql.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2_storage::col_delta::{run_pg, run_pg_out};
use crate::f2_storage::tier::{
    SIFT_TIER_OK, SiftTierErrC, SiftTierPlanRangeC, SiftTierRawRangeC, sift_tier_plan_ranges,
};
use crate::f2_storage::tier_obj::{SiftTierPartRefC, sift_tier_ref_key};
use crate::f2d_storage_ffi::abi_structs::CSiftF2Store;
use crate::f2d_storage_ffi::err_from_buf;
use crate::r3_f2_pc_ffi::pg_alloc_cur;
use crate::r3_f2_pc_ffi::tier_cache_api::{sift_tier_cache_forget, sift_tier_cache_stats};
use crate::r3_f2_pc_ffi::tier_io::{CTierOpen, sift_rs_tier_open, sift_tier_uri_check};
use crate::r3_f2_pc_ffi::tier_policy_ffi::{
    CSiftTierPolicy, CSiftTierPolicyRow, CSiftTtlPolicy, CTierPgOp, ERRCODE_DATETIME_RANGE,
    ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_INSUFFICIENT_PRIV, ERRCODE_INVALID_PARAM,
    ERRCODE_LOCK_NOT_AVAIL, ERRCODE_NOT_NULL, ERRCODE_PREREQ_STATE, ERRCODE_SYSTEM_ERROR,
    ERRCODE_WRONG_OBJECT_TYPE, PG_ERROR, pg_ereport, policy_row_by_relid, sift_tier_backend,
    sift_tier_cache, sift_tier_time_slot, tier_op, tier_policy_by_id_impl, tier_raise_err,
    tier_refs_impl,
};
use crate::r3_f2_pc_ffi::tier_prefetch::CTierVia;
use crate::r3_f2_pc_ffi::tier_remote::sift_tier_remote_close;
use crate::r3_f2_pc_ffi::tier_remote_api::{
    sift_tier_close, sift_tier_remote_open, sift_tier_remote_read_ranges,
};
use crate::r3_f2_pc_ffi::tier_step_ffi::ttl_unmark_all_impl;
use crate::r3_f2_pc_ffi::tier_step_run::tier_reclaim_impl;
use crate::r3_f2_pc_ffi::tier_upload::CTierRemote;
use sift_abi::ffi::CByteRange;

const ACL_MAINTAIN: u64 = 16_384;
const SIFT_RETENTION_ACL: u64 = 24;
const PG_NO_LOCK: c_int = 0;
const PG_ACCESS_SHARE_LOCK: c_int = 1;
const SIFT_FORMAT2_MAJOR: c_int = 2;
const SIFT_ROCOMPAT_TTL: u64 = 16;
const SIFT_F24_REMOTE_OBJECT_V2: u64 = 1 << 49;
const SIFT_TIER_OBJ_V2: u32 = 8;
use sift_abi::pg::USECS_PER_DAY;
const USECS_PER_YEAR: i64 = USECS_PER_DAY * 1461 / 4;
const MONTHS_PER_YEAR: i64 = 12;
const DAYS_PER_MONTH: i64 = 30;

struct RelCloseGuard {
    rel: *mut c_void,
    lockmode: c_int,
}

impl Drop for RelCloseGuard {
    fn drop(&mut self) {
        if !self.rel.is_null() {
            let mut op = CTierPgOp {
                rel: self.rel,
                n0: 4,
                n1: self.lockmode,
                ..Default::default()
            };
            // SAFETY: closes relation with lockmode.
            unsafe { crate::r3_f2_pc_ffi::tier_policy_ffi::sift_tier_pg_info(5, &mut op) };
        }
    }
}

pub(crate) fn rel_name(rel: *mut c_void) -> String {
    let mut info = CTierPgOp {
        rel,
        ..Default::default()
    };
    unsafe { crate::r3_f2_pc_ffi::tier_policy_ffi::sift_tier_pg_info(1, &mut info) };
    if info.s0.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(info.s0) }
            .to_string_lossy()
            .into_owned()
    }
}

fn open_f2_rel(relid: u32, any_of: u64, fn_name: &str) -> Result<RelCloseGuard, SiftError> {
    let fnc = CString::new(fn_name).unwrap_or_default();
    let mut op = CTierPgOp {
        n0: 0,
        s0: fnc.as_ptr(),
        u0: u64::from(relid),
        u1: any_of,
        ..Default::default()
    };
    tier_op(22, &mut op)?;
    let guard = RelCloseGuard {
        rel: op.rel,
        lockmode: PG_NO_LOCK,
    };
    let mut ri = CTierPgOp {
        rel: op.rel,
        ..Default::default()
    };
    unsafe { crate::r3_f2_pc_ffi::tier_policy_ffi::sift_tier_pg_info(1, &mut ri) };
    let rname = if ri.s0.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(ri.s0) }
            .to_string_lossy()
            .into_owned()
    };
    if !ri.b1 && !ri.b2 {
        pg_ereport(
            PG_ERROR,
            ERRCODE_WRONG_OBJECT_TYPE,
            &format!("\"{rname}\" is not a sift_table or a sift_col index"),
            None,
        )?;
    }
    if op.n1 != SIFT_FORMAT2_MAJOR {
        let hint = if ri.b1 {
            None
        } else {
            Some(format!("Run sift.upgrade_table(\"{rname}\")."))
        };
        pg_ereport(
            PG_ERROR,
            ERRCODE_FEATURE_NOT_SUPPORTED,
            &format!(
                "\"{rname}\" is a Format 1 relation: object storage tiering and TTL need Format 2.0"
            ),
            hint.as_deref(),
        )?;
    }
    Ok(guard)
}

fn require_superuser(what: &str) -> Result<(), SiftError> {
    let mut gi = CTierPgOp::default();
    unsafe { crate::r3_f2_pc_ffi::tier_policy_ffi::sift_tier_pg_info(0, &mut gi) };
    if !gi.b0 {
        pg_ereport(
            PG_ERROR,
            ERRCODE_INSUFFICIENT_PRIV,
            &format!("must be superuser to {what}"),
            Some(
                "A tier policy names a directory of the server or an object store that the server reaches with its own credentials.",
            ),
        )?;
    }
    Ok(())
}

fn interval_us(iv: *const c_void) -> Result<i64, SiftError> {
    let mut op = CTierPgOp {
        p0: iv.cast_mut(),
        ..Default::default()
    };
    unsafe { crate::r3_f2_pc_ffi::tier_policy_ffi::sift_tier_pg_info(7, &mut op) };
    let time = op.i0;
    let day = i64::from(op.n0);
    let month = i64::from(op.n1);
    let d_us = day.checked_mul(USECS_PER_DAY);
    let m_us = (month % MONTHS_PER_YEAR).checked_mul(DAYS_PER_MONTH * USECS_PER_DAY);
    let y_us = (month / MONTHS_PER_YEAR).checked_mul(USECS_PER_YEAR);
    let total = d_us
        .and_then(|d| time.checked_add(d))
        .and_then(|u| m_us.and_then(|m| u.checked_add(m)))
        .and_then(|u| y_us.and_then(|y| u.checked_add(y)));
    match total {
        Some(us) => Ok(us),
        None => {
            pg_ereport(
                PG_ERROR,
                ERRCODE_DATETIME_RANGE,
                "interval out of range",
                None,
            )?;
            unreachable!()
        }
    }
}

fn require_positive_interval(iv: *const c_void, name: &str) -> Result<i64, SiftError> {
    let us = interval_us(iv)?;
    if us <= 0 {
        pg_ereport(
            PG_ERROR,
            ERRCODE_INVALID_PARAM,
            &format!("{name} must be longer than zero"),
            None,
        )?;
    }
    Ok(us)
}

fn require_no_remote_parts(rel: *mut c_void, what: &str) -> Result<(), SiftError> {
    let mut mo = CTierPgOp {
        rel,
        n0: 0,
        ..Default::default()
    };
    tier_op(9, &mut mo)?;
    if mo.u0 > 0 {
        let rname = rel_name(rel);
        pg_ereport(
            PG_ERROR,
            ERRCODE_PREREQ_STATE,
            &format!("\"{rname}\" has {} parts in object storage: {what}", mo.u0),
            Some(
                "A part leaves object storage when it expires (sift.set_ttl on a table) or when the relation is rewritten; sift.tier_status lists them.",
            ),
        )?;
    }
    Ok(())
}

fn require_store_reclaimed(rel: *mut c_void, old: &CSiftTierPolicy) -> Result<(), SiftError> {
    let left = unsafe { tier_reclaim_impl(rel, old)? };
    let rname = rel_name(rel);
    if left < 0 {
        pg_ereport(
            PG_ERROR,
            ERRCODE_LOCK_NOT_AVAIL,
            &format!("the maintenance of \"{rname}\" is running"),
            Some("Try again in a moment."),
        )?;
    }
    if left > 0 {
        pg_ereport(
            PG_ERROR,
            ERRCODE_PREREQ_STATE,
            &format!(
                "the object store of \"{rname}\" holds {left} objects of parts that left the relation"
            ),
            Some(
                "A standby or a recovery may still read them; they are deleted once the grace of the standbys is over: try again then.",
            ),
        )?;
    }
    Ok(())
}

fn check_location(uri: *const c_char, endpoint: *const c_char) -> Result<(), SiftError> {
    let mut err = SiftTierErrC::default();
    if unsafe { sift_tier_uri_check(uri, &mut err) } != SIFT_TIER_OK {
        tier_raise_err(
            err.code,
            &err,
            "the location of the tier policy is not valid",
        )?;
    }
    let open = CTierOpen {
        uri,
        endpoint,
        curl_soname: ptr::null(),
        getenv_fn: None,
    };
    let mut be = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe { sift_rs_tier_open(&open, &mut err, &mut be, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if be.is_null() {
        tier_raise_err(
            err.code,
            &err,
            "the object store of the tier policy cannot be used",
        )?;
    }
    unsafe { sift_tier_close(be) };
    Ok(())
}

fn new_scope_id() -> Result<u64, SiftError> {
    loop {
        let mut op = CTierPgOp::default();
        tier_op(26, &mut op)?;
        if !op.b0 {
            pg_ereport(
                PG_ERROR,
                ERRCODE_SYSTEM_ERROR,
                "could not generate a random namespace for the objects",
                None,
            )?;
        }
        let id = op.u0 & (i64::MAX as u64);
        if id != 0 {
            return Ok(id);
        }
    }
}

/// # Safety
/// Backing entrypoint for `sift_set_tier_policy` in `f2_tier_pg.c`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tier_sql_set_policy(
    relid: u32,
    uri: *const c_char,
    move_after: *const c_void,
    endpoint: *const c_char,
) -> bool {
    run_pg_out(ptr::null_mut(), false, || {
        require_superuser("set a tier policy")?;
        let guard = open_f2_rel(relid, ACL_MAINTAIN, "sift.set_tier_policy()")?;
        let rel = guard.rel;
        let ma_us = require_positive_interval(move_after, "move_after")?;
        let mut sop = CTierPgOp {
            rel,
            ..Default::default()
        };
        tier_op(21, &mut sop)?;
        let store = unsafe { &*sop.p0.cast::<CSiftF2Store>() };
        if store.spec.time_cols[0] == 0 {
            let rname = rel_name(rel);
            pg_ereport(
                PG_ERROR,
                ERRCODE_FEATURE_NOT_SUPPORTED,
                &format!("\"{rname}\" has no date or timestamp column to age its parts by"),
                Some(
                    "Tiering moves a part by the age of a date or timestamp column of the index: add one.",
                ),
            )?;
        }
        check_location(uri, endpoint)?;
        let mut old = CSiftTierPolicy::default();
        let has_old = policy_row_by_relid(relid, &mut old)?;
        let mut changed = true;
        fn insert_policy_row(
            rel: *mut c_void,
            uri: *const c_char,
            move_after: *const c_void,
            endpoint: *const c_char,
        ) -> Result<(), SiftError> {
            let scope = new_scope_id()?;
            let mut pop = CTierPgOp {
                rel,
                n0: 0,
                s0: uri,
                p0: move_after.cast_mut(),
                s1: endpoint,
                u0: scope,
                ..Default::default()
            };
            tier_op(4, &mut pop)
        }

        if !has_old {
            insert_policy_row(rel, uri, move_after, endpoint)?;
        } else {
            let same_uri =
                unsafe { CStr::from_ptr(old.uri).to_bytes() == CStr::from_ptr(uri).to_bytes() };
            let same_ep = match (old.endpoint.is_null(), endpoint.is_null()) {
                (true, true) => true,
                (false, false) => unsafe {
                    CStr::from_ptr(old.endpoint).to_bytes() == CStr::from_ptr(endpoint).to_bytes()
                },
                _ => false,
            };
            if same_uri && same_ep {
                changed = old.move_after_us != ma_us;
                if changed {
                    let mut uop = CTierPgOp {
                        rel,
                        n0: 1,
                        p0: move_after.cast_mut(),
                        ..Default::default()
                    };
                    tier_op(4, &mut uop)?;
                }
            } else {
                require_no_remote_parts(
                    rel,
                    "the location of the policy cannot change until they are gone",
                )?;
                require_store_reclaimed(rel, &old)?;
                let mut dop = CTierPgOp {
                    rel,
                    n0: 2,
                    ..Default::default()
                };
                tier_op(4, &mut dop)?;
                insert_policy_row(rel, uri, move_after, endpoint)?;
            }
        }
        Ok(changed)
    })
}

/// # Safety
/// Backing entrypoint for `sift_clear_tier_policy` in `f2_tier_pg.c`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tier_sql_clear_policy(relid: u32) -> bool {
    run_pg_out(ptr::null_mut(), false, || {
        require_superuser("clear a tier policy")?;
        let guard = open_f2_rel(relid, ACL_MAINTAIN, "sift.clear_tier_policy()")?;
        let rel = guard.rel;
        let mut old = CSiftTierPolicy::default();
        let had = policy_row_by_relid(relid, &mut old)?;
        if had {
            require_no_remote_parts(rel, "the policy cannot be cleared until they are gone")?;
            require_store_reclaimed(rel, &old)?;
            let mut dop = CTierPgOp {
                rel,
                n0: 2,
                ..Default::default()
            };
            tier_op(4, &mut dop)?;
        }
        Ok(had)
    })
}

fn set_ttl_flag(rel: *mut c_void, on: bool) -> Result<(), SiftError> {
    let mut op = CTierPgOp {
        rel,
        b0: on,
        ..Default::default()
    };
    tier_op(25, &mut op)
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_ttl_rearm_rocompat`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ttl_rearm_rocompat(rel: *mut c_void) -> bool {
    run_pg_out(rel, false, || {
        let mut pol = CSiftTtlPolicy::default();
        let mut pop = CTierPgOp {
            rel,
            p0: (&raw mut pol).cast(),
            ..Default::default()
        };
        tier_op(2, &mut pop)?;
        if !pop.b1 {
            return Ok(false);
        }
        let mut mo = CTierPgOp {
            rel,
            n0: 0,
            ..Default::default()
        };
        tier_op(9, &mut mo)?;
        if (mo.u2 & SIFT_ROCOMPAT_TTL) != 0 {
            return Ok(false);
        }
        set_ttl_flag(rel, true)?;
        Ok(true)
    })
}

/// # Safety
/// Backing entrypoint for `sift_set_ttl` in `f2_tier_pg.c`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tier_sql_set_ttl(
    relid: u32,
    col: *const c_char,
    clear: bool,
    retention: *const c_void,
) -> bool {
    run_pg_out(ptr::null_mut(), false, || {
        let mut pre = CTierPgOp {
            n0: 3,
            u0: u64::from(relid),
            ..Default::default()
        };
        tier_op(22, &mut pre)?;
        let guard = open_f2_rel(relid, SIFT_RETENTION_ACL, "sift.set_ttl()")?;
        let rel = guard.rel;
        let mut ri = CTierPgOp {
            rel,
            ..Default::default()
        };
        unsafe { crate::r3_f2_pc_ffi::tier_policy_ffi::sift_tier_pg_info(1, &mut ri) };
        let rname = rel_name(rel);
        if ri.b1 {
            pg_ereport(
                PG_ERROR,
                ERRCODE_FEATURE_NOT_SUPPORTED,
                &format!(
                    "\"{rname}\" is a sift_col index: a TTL would drop index entries of rows its table keeps"
                ),
                Some(
                    "Set the TTL on the sift_table, or delete the old rows of the table and let the index follow.",
                ),
            )?;
        }
        let mut old = CSiftTtlPolicy::default();
        let mut qop = CTierPgOp {
            rel,
            p0: (&raw mut old).cast(),
            ..Default::default()
        };
        tier_op(2, &mut qop)?;
        let mut had = qop.b1;
        if clear {
            if had {
                let mut dop = CTierPgOp {
                    rel,
                    n0: 4,
                    ..Default::default()
                };
                tier_op(4, &mut dop)?;
                ttl_unmark_all_impl(rel)?;
                set_ttl_flag(rel, false)?;
            }
        } else {
            let _ = require_positive_interval(retention, "retention")?;
            let mut pub_op = CTierPgOp {
                rel,
                ..Default::default()
            };
            tier_op(23, &mut pub_op)?;
            if pub_op.b0 {
                pg_ereport(
                    PG_ERROR,
                    ERRCODE_FEATURE_NOT_SUPPORTED,
                    &format!(
                        "\"{rname}\" is in a logical publication: its subscribers would keep the rows of the dropped parts"
                    ),
                    Some(
                        "Remove the table from logical publications or use DELETE to replicate row deletions.",
                    ),
                )?;
            }
            let mut sop = CTierPgOp {
                rel,
                ..Default::default()
            };
            tier_op(21, &mut sop)?;
            let store = sop.p0.cast::<CSiftF2Store>();
            let mut aop = CTierPgOp {
                rel,
                s0: col,
                ..Default::default()
            };
            tier_op(24, &mut aop)?;
            let col_s = unsafe { CStr::from_ptr(col) }.to_string_lossy();
            if aop.n0 == 0 || unsafe { sift_tier_time_slot(rel, store, col) } < 0 {
                pg_ereport(
                    PG_ERROR,
                    ERRCODE_INVALID_PARAM,
                    &format!("\"{col_s}\" is not a time column of \"{rname}\""),
                    Some(
                        "The TTL runs on one of the first date or timestamp columns of the table (those of key_order first).",
                    ),
                )?;
            }
            if !aop.b0 {
                let qcol = unsafe { CStr::from_ptr(aop.s1) }.to_string_lossy();
                pg_ereport(
                    PG_ERROR,
                    ERRCODE_NOT_NULL,
                    &format!("column \"{col_s}\" of \"{rname}\" allows NULL"),
                    Some(&format!(
                        "A row without a time would be dropped with the part it is in: ALTER TABLE ... ALTER COLUMN {qcol} SET NOT NULL."
                    )),
                )?;
            }
            if had
                && unsafe { CStr::from_ptr(old.col).to_bytes() != CStr::from_ptr(col).to_bytes() }
            {
                ttl_unmark_all_impl(rel)?;
            }
            let mut pop = CTierPgOp {
                rel,
                n0: 3,
                s0: col,
                p0: retention.cast_mut(),
                ..Default::default()
            };
            tier_op(4, &mut pop)?;
            set_ttl_flag(rel, true)?;
            had = true;
        }
        Ok(had)
    })
}

fn may_read_policy(relid: u32) -> bool {
    let mut op = CTierPgOp {
        u0: u64::from(relid),
        ..Default::default()
    };
    unsafe { crate::r3_f2_pc_ffi::tier_policy_ffi::sift_tier_pg_info(6, &mut op) };
    op.b0
}

/// # Safety
/// Backing entrypoint for `sift_tier_status` in `f2_tier_pg.c`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tier_sql_status(rsi: *mut c_void) {
    run_pg(ptr::null_mut(), || {
        let mut all = CTierPgOp::default();
        tier_op(3, &mut all)?;
        let rows = unsafe {
            crate::guard::opt_slice(all.p0.cast::<CSiftTierPolicyRow>(), all.n0.max(0) as usize)
        };
        for row in rows {
            if !may_read_policy(row.relid) {
                continue;
            }
            let mut oop = CTierPgOp {
                n0: 2,
                u0: u64::from(row.relid),
                ..Default::default()
            };
            tier_op(22, &mut oop)?;
            if oop.rel.is_null() {
                continue;
            }
            let _guard = RelCloseGuard {
                rel: oop.rel,
                lockmode: PG_ACCESS_SHARE_LOCK,
            };
            let mut ri = CTierPgOp {
                rel: oop.rel,
                ..Default::default()
            };
            unsafe { crate::r3_f2_pc_ffi::tier_policy_ffi::sift_tier_pg_info(1, &mut ri) };
            if !(may_read_policy(row.relid) && (ri.b1 || ri.b2) && oop.n1 == SIFT_FORMAT2_MAJOR) {
                continue;
            }
            let mut ro = CTierPgOp {
                rel: oop.rel,
                n0: 1,
                ..Default::default()
            };
            tier_op(9, &mut ro)?;
            let refs = unsafe {
                crate::guard::opt_slice(ro.p0.cast::<SiftTierPartRefC>(), ro.n1.max(0) as usize)
            };
            let uri_s = unsafe { CStr::from_ptr(row.uri) }.to_string_lossy();
            let sep = if uri_s.ends_with('/') { "" } else { "/" };
            for r in refs {
                let mut key: [c_char; 160] = [0; 160];
                unsafe { sift_tier_ref_key(key.as_mut_ptr(), key.len(), row.scope_id, r) };
                let key_s = unsafe { CStr::from_ptr(key.as_ptr()) }.to_string_lossy();
                let full_uri = CString::new(format!("{uri_s}{sep}{key_s}")).unwrap_or_default();
                let mut put = CTierPgOp {
                    p0: rsi,
                    u0: ri.u0,
                    u1: u64::from(r.part_id),
                    u2: r.part_gen,
                    s0: full_uri.as_ptr(),
                    i0: r.byte_len as i64,
                    i1: r.tiered_at,
                    p1: r.expires_at as usize as *mut c_void,
                    b0: r.expires_at == 0,
                    ..Default::default()
                };
                tier_op(27, &mut put)?;
            }
        }
        Ok(())
    });
}

// ---- SIFT_TESTING SQL helpers ----

fn open_test_target(relid: u32) -> Result<RelCloseGuard, SiftError> {
    let mut op = CTierPgOp {
        n0: 1,
        u0: u64::from(relid),
        ..Default::default()
    };
    tier_op(22, &mut op)?;
    Ok(RelCloseGuard {
        rel: op.rel,
        lockmode: PG_ACCESS_SHARE_LOCK,
    })
}

/// # Safety
/// Backing entrypoint for `sift_test_tier_evict_cache`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tier_test_evict_cache(relid: u32) -> i64 {
    run_pg_out(ptr::null_mut(), 0, || {
        let g = open_test_target(relid)?;
        let mut n = 0i32;
        let refs_p = unsafe { tier_refs_impl(g.rel, &mut n)? };
        if n <= 0 {
            return Err(SiftError::invariant(
                "sift: expected at least one remote part",
            ));
        }
        let refs = unsafe { crate::guard::opt_slice(refs_p, n as usize) };
        let mut policy = CSiftTierPolicy::default();
        unsafe { tier_policy_by_id_impl(g.rel, refs[0].policy_id, &mut policy)? };
        let cache = unsafe { sift_tier_cache(&policy) };
        for r in refs {
            unsafe { sift_tier_cache_forget(cache.cast(), r, 0, r.byte_len) };
        }
        Ok(i64::from(n))
    })
}

/// # Safety
/// Backing entrypoint for `sift_test_tier_batch`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tier_test_batch(relid: u32, want_shared: bool) -> i64 {
    run_pg_out(ptr::null_mut(), 0, || {
        let g = open_test_target(relid)?;
        let mut n = 0i32;
        let refs_p = unsafe { tier_refs_impl(g.rel, &mut n)? };
        if n != 1 {
            return Err(SiftError::invariant("sift: expected one remote part"));
        }
        let r0 = unsafe { &*refs_p };
        let mut policy = CSiftTierPolicy::default();
        unsafe { tier_policy_by_id_impl(g.rel, r0.policy_id, &mut policy)? };
        let via = CTierVia {
            be: unsafe { sift_tier_backend(&policy) }.cast(),
            cache: unsafe { sift_tier_cache(&policy) },
        };
        let mut key: [c_char; 160] = [0; 160];
        unsafe { sift_tier_ref_key(key.as_mut_ptr(), key.len(), policy.scope_id, r0) };
        let mut remote: *mut CTierRemote = ptr::null_mut();
        let mut err = SiftTierErrC::default();
        if unsafe { sift_tier_remote_open(&via, key.as_ptr(), r0, &mut remote, &mut err) }
            != SIFT_TIER_OK
        {
            tier_raise_err(err.code, &err, "cannot open the remote part")?;
        }
        let stats = unsafe { &*sift_tier_cache_stats(via.cache.cast()) };
        let (hits, misses, shared_hits) = (stats.hits, stats.misses, stats.shared_hits);
        let rem = unsafe { &*remote };
        if rem.hdr.nranges == 0 {
            unsafe { sift_tier_remote_close(remote) };
            return Err(SiftError::invariant("sift: expected a checksum range"));
        }
        let off0 = unsafe { (*rem.ranges).off };
        let reqs = [
            CByteRange {
                off: off0,
                len: 1,
                dst_off: 0,
            },
            CByteRange {
                off: off0,
                len: 1,
                dst_off: 1,
            },
            CByteRange {
                off: off0,
                len: 1,
                dst_off: 2,
            },
        ];
        let mut bytes: [c_char; 3] = [0; 3];
        let rc = unsafe {
            sift_tier_remote_read_ranges(
                &via,
                remote,
                reqs.as_ptr(),
                3,
                bytes.as_mut_ptr(),
                &mut err,
            )
        };
        unsafe { sift_tier_remote_close(remote) };
        if rc != SIFT_TIER_OK {
            tier_raise_err(err.code, &err, "cannot read the remote part")?;
        }
        if bytes[0] != bytes[1] || bytes[1] != bytes[2] {
            return Err(SiftError::invariant("sift: overlapping reads disagree"));
        }
        let st_now = unsafe { &*sift_tier_cache_stats(via.cache.cast()) };
        if want_shared {
            let v = if st_now.shared_hits > shared_hits {
                st_now.shared_hits - shared_hits
            } else {
                st_now.shared_hits
            };
            Ok(v as i64)
        } else {
            Ok(((st_now.hits - hits) + (st_now.misses - misses)) as i64)
        }
    })
}

/// # Safety
/// Backing entrypoint for `sift_test_tier_point_pages`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tier_test_point_pages(relid: u32, part_gen: u64) -> i32 {
    run_pg_out(ptr::null_mut(), 0, || {
        let g = open_test_target(relid)?;
        let mut rref: SiftTierPartRefC = unsafe { core::mem::zeroed() };
        let mut pages = 0i32;
        let mut fo = CTierPgOp {
            rel: g.rel,
            n0: 2,
            i1: part_gen as i64,
            p0: (&raw mut rref).cast(),
            p1: (&raw mut pages).cast(),
            ..Default::default()
        };
        tier_op(9, &mut fo)?;
        Ok(if fo.b0 { pages } else { -pages })
    })
}

/// # Safety
/// Backing entrypoint for `sift_test_tier_ref_info`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tier_test_ref_info(relid: u32, part_gen: u64) -> *mut c_char {
    run_pg_out(ptr::null_mut(), ptr::null_mut(), || {
        let g = open_test_target(relid)?;
        let mut rref: SiftTierPartRefC = unsafe { core::mem::zeroed() };
        let mut fo = CTierPgOp {
            rel: g.rel,
            n0: 2,
            i1: part_gen as i64,
            p0: (&raw mut rref).cast(),
            p1: ptr::null_mut(),
            ..Default::default()
        };
        tier_op(9, &mut fo)?;
        let compat_v2 = i32::from(((fo.i0 as u64) & SIFT_F24_REMOTE_OBJECT_V2) != 0);
        let text = if !fo.b0 {
            "missing".to_owned()
        } else if (rref.flags & SIFT_TIER_OBJ_V2) != 0 {
            let root_off = u64::from_le_bytes(rref.tail[0..8].try_into().unwrap_or([0; 8]));
            let root_len = u32::from_le_bytes(rref.tail[8..12].try_into().unwrap_or([0; 4]));
            format!("v2:root_off={root_off}:root_len={root_len}:compat_v2={compat_v2}")
        } else {
            format!("v1:byte_len={}:compat_v2={compat_v2}", rref.byte_len)
        };
        let dst = pg_alloc_cur(text.len() + 1, true)?;
        unsafe { ptr::copy_nonoverlapping(text.as_ptr(), dst, text.len()) };
        Ok(dst.cast())
    })
}

/// # Safety
/// Backing entrypoint for `sift_test_tier_plan_ranges`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_tier_test_plan_ranges(
    offs: *const i64,
    lens: *const i64,
    n: c_int,
) -> *mut c_char {
    run_pg_out(ptr::null_mut(), ptr::null_mut(), || {
        let nu = n.max(0) as usize;
        let (os, ls) = unsafe {
            (
                crate::guard::opt_slice(offs, nu),
                crate::guard::opt_slice(lens, nu),
            )
        };
        let raw: Vec<SiftTierRawRangeC> = os
            .iter()
            .zip(ls.iter())
            .map(|(&o, &l)| SiftTierRawRangeC {
                off: o as u64,
                len: l as u64,
            })
            .collect();
        let mut plan: *mut SiftTierPlanRangeC = ptr::null_mut();
        let nplan = unsafe { sift_tier_plan_ranges(raw.as_ptr(), n, &mut plan) };
        let mut out = String::new();
        for i in 0..nplan.max(0) as usize {
            if i > 0 {
                out.push(',');
            }
            let p = unsafe { &*plan.add(i) };
            out.push_str(&format!(
                "{}:{}:{}:{}",
                p.off, p.len, p.useful_bytes, p.gap_bytes
            ));
        }
        if !plan.is_null() {
            unsafe { crate::c_host::sift_host_free(plan.cast()) };
        }
        let dst = pg_alloc_cur(out.len() + 1, true)?;
        unsafe { ptr::copy_nonoverlapping(out.as_ptr(), dst, out.len()) };
        Ok(dst.cast())
    })
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_ttl_policy_put`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ttl_policy_put(
    rel: *mut c_void,
    col: *const c_char,
    retention: *mut c_void,
) {
    crate::f2_storage::col_delta::run_pg(rel, || {
        let mut op = CTierPgOp {
            rel,
            n0: 3,
            s0: col,
            p0: retention,
            ..Default::default()
        };
        tier_op(4, &mut op)
    });
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_ttl_policy_delete`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ttl_policy_delete(rel: *mut c_void) {
    crate::f2_storage::col_delta::run_pg(rel, || {
        let mut op = CTierPgOp {
            rel,
            n0: 4,
            ..Default::default()
        };
        tier_op(4, &mut op)
    });
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_tier_policy_all`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_policy_all(n: *mut c_int) -> *mut super::CSiftTierPolicyRow {
    run_pg_out(ptr::null_mut(), ptr::null_mut(), || {
        let mut op = CTierPgOp::default();
        tier_op(3, &mut op)?;
        unsafe { *n = op.n0 };
        Ok(op.p0.cast())
    })
}
