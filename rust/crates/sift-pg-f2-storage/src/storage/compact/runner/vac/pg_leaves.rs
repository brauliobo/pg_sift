use crate::f2::manifest::mf::io::CSiftManifestEdit;
use crate::f2::storage::abi::base::CExtent;
use crate::f2::storage::abi::consts::SIFT_FORMAT2_MAJOR;
use crate::f2::storage::abi::structs::{CSiftF2Store, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::col_delta::run_pg_out;
use crate::f2::storage::compact::core::SiftDropResult;
use crate::f2::storage::compact::runner::pg_try::pg_try;
use crate::f2::storage::tier::policy::{
    CSiftTierPolicy, CSiftTtlPolicy, ERRCODE_NOT_NULL, PG_ERROR, POLICY_INVALID_PARAMETER,
    POLICY_UNSUPPORTED, WRONG_OBJECT_SQLSTATE, pg_ereport,
};
use core::ffi::{CStr, c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_pg_table::types::CSiftF2GranuleBuf;
unsafe extern "C" {

    #[link_name = "sift_pg_check_interrupts"]
    pub fn sift_f2_pg_check_interrupts_try(err: *mut SiftErrBuf) -> sift_abi::SiftStatus;
}
use crate::f2::storage::compact::runner::f2cv_vac_op::{sift_col_meta_read, sift_f2st_phase_visit};
#[inline]
unsafe fn sift_derived_request_for_base(rel: *mut HostRel) {
    unsafe { crate::host::sift_derived_request_for_base(rel.cast()) };
}
use crate::f2::storage::compact::runner::f2cv_op::{
    sift_vac_drop_clock_horizon, sift_vac_rel_close_nolock,
};
use crate::f2::storage::tier::policy::{CTierPgOp, sift_tier_pg_info, sift_tier_pg_op_try};
pub fn sift_f2v_check_interrupts() {
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { sift_f2_pg_check_interrupts_try(&mut eb) };
}
pub fn sift_f2v_visit(tag: c_int) {
    sift_f2st_phase_visit(10 + tag);
}
#[inline]
pub unsafe fn sift_f2v_drop_store_has_reclaim(store: *const CSiftF2Store) -> bool {
    unsafe { (*(*store).host).reclaim_dead_blobs.is_some() }
}
pub unsafe fn sift_f2v_drop_reclaim_granule<T>(
    rel: *mut HostRel,
    store: *mut CSiftF2Store,
    gb: *mut CSiftF2GranuleBuf,
    v: *mut T,
) {
    unsafe {
        let gbr = &*gb.cast::<crate::f2::storage::store::types_scan::CSiftF2GranuleBuf>();
        let nwords = usize::from(gbr.nrows).div_ceil(64).max(1);
        let cur = crate::f2::storage::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut());
        if let Ok(p) =
            crate::f2::storage::common::pg_alloc_in(cur, nwords * size_of::<u64>(), false)
        {
            sift_pg_base::guard::opt_slice_mut(p, nwords * size_of::<u64>()).fill(0xFF);
            if let Some(f) = (*(*store).host).reclaim_dead_blobs {
                f(rel, store, (&raw const gbr.view).cast(), p.cast(), v.cast());
            }
            crate::c::sift_host_free(p);
        }
    }
}
pub unsafe fn sift_f2v_drop_read_anchor(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
    out: *mut u8,
) {
    unsafe {
        let a = crate::f2::manifest::mf::rt_parts::sift_manifest_read_col_delta(rel, e.cast());
        sift_pg_base::guard::copy_opt((&raw const a).cast::<u8>(), out, size_of_val(&a));
    }
}

pub unsafe fn sift_f2v_drop_commit_manifest(
    rel: *mut HostRel,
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
        release: rel_ext,
        nrelease: nrel,
        ..Default::default()
    };
    unsafe {
        let _ = crate::f2::manifest::mf::rt_write::sift_manifest_commit(rel, &ed);
    }
}
pub unsafe fn sift_f2v_meta_version(rel: *mut HostRel) -> u64 {
    unsafe { sift_col_meta_read(rel).manifest_version }
}
pub unsafe fn sift_f2v_meta_read<T>(rel: *mut HostRel, out: *mut T) {
    unsafe {
        let m = sift_col_meta_read(rel);
        sift_pg_base::guard::copy_opt(
            (&raw const m).cast::<u8>(),
            out.cast::<u8>(),
            size_of::<SiftColMetaPageData>(),
        );
    }
}
pub unsafe fn sift_f2v_meta_compat_flags(rel: *mut HostRel) -> u64 {
    unsafe { sift_col_meta_read(rel).common.compat_flags }
}
pub unsafe fn sift_f2v_read_col_delta_anchor(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
    npages_out: &mut u32,
    flags_out: &mut u16,
    head_out: &mut u32,
) {
    unsafe {
        let a = crate::f2::manifest::mf::rt_parts::sift_manifest_read_col_delta(rel, e.cast());
        *npages_out = u32::from(a.npages);
        *flags_out = a.flags;
        *head_out = a.delta_head_blkno;
    }
}
pub unsafe fn sift_f2v_has_tier_or_ttl(rel: *mut HostRel) -> bool {
    unsafe {
        let mut tier = CSiftTierPolicy::default();
        let mut ttl = CSiftTtlPolicy::default();
        crate::f2::storage::tier::policy::sift_tier_policy_of(rel, &mut tier)
            || crate::f2::storage::tier::policy::sift_ttl_policy_of(rel, &mut ttl)
    }
}
#[cfg(feature = "testing")]
pub use crate::f2::storage::root::cache::sift_plan_cache_directory as sift_f2v_plan_cache_dir;
pub unsafe extern "C" fn sift_rs_drop_parts_before(
    relid: u32,
    cutoff: i64,
    col: *const c_char,
    out: *mut SiftDropResult,
) {
    unsafe {
        run_pg_out(ptr::null_mut(), (), || {
            let mut eb = SiftErrBuf::default();
            let mut p_op = CTierPgOp {
                n0: 4,
                s0: c"sift.drop_parts_before()".as_ptr(),
                ..Default::default()
            };
            let st = sift_tier_pg_op_try(22, &mut p_op, &mut eb);
            if st != sift_abi::SiftStatus::Ok {
                return Err(crate::f2::storage::common::err_from_buf(st, &eb));
            }
            if cutoff == i64::MIN || cutoff == i64::MAX {
                return pg_ereport(
                    PG_ERROR,
                    POLICY_INVALID_PARAMETER,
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
            let st = sift_tier_pg_op_try(22, &mut o_op, &mut eb);
            if st != sift_abi::SiftStatus::Ok {
                return Err(crate::f2::storage::common::err_from_buf(st, &eb));
            }
            let rel = o_op.rel;
            let major = o_op.n1;
            let mut ri = CTierPgOp {
                rel,
                ..Default::default()
            };
            sift_tier_pg_info(1, &mut ri);
            let relname = ri.s0;
            let is_idx = ri.b0;
            let is_tbl = ri.b2;
            let rname = if relname.is_null() {
                ""
            } else {
                { CStr::from_ptr(relname) }.to_str().unwrap_or("")
            };
            if is_idx {
                return pg_ereport(
                    PG_ERROR,
                    POLICY_UNSUPPORTED,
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
                    WRONG_OBJECT_SQLSTATE,
                    &format!("\"{rname}\" is not a sift_table"),
                    None,
                );
            }
            if major != SIFT_FORMAT2_MAJOR {
                return pg_ereport(
                    PG_ERROR,
                    POLICY_UNSUPPORTED,
                    &format!(
                        "\"{rname}\" is a Format 1 sift_table: dropping its parts needs Format 2.0"
                    ),
                    Some(&format!("Run sift.upgrade_table(\"{rname}\").")),
                );
            }
            let in_pub = pg_try(move || crate::host::sift_tbl_check_publication(rel))?;
            if in_pub {
                return pg_ereport(
                    PG_ERROR,
                    POLICY_UNSUPPORTED,
                    &format!(
                        "\"{rname}\" is in a logical publication: its subscribers would keep the rows of the dropped parts"
                    ),
                    Some(
                        "Remove the table from logical publications or use DELETE to replicate row deletions.",
                    ),
                );
            }
            let store = pg_try(move || crate::f2::storage::store::sift_f2_store_open(rel))?;
            let mut name_ptr = col;
            if name_ptr.is_null() {
                let mut ttl = CSiftTtlPolicy::default();
                let ttl_p = &raw mut ttl;
                let has_ttl = pg_try(move || {
                    crate::f2::storage::tier::policy::sift_ttl_policy_of(rel, ttl_p)
                })?;
                if has_ttl {
                    name_ptr = ttl.col;
                }
            }
            let leaf0 = (*store).spec.time_cols[0] - 1;
            if name_ptr.is_null() && leaf0 < 0 {
                return pg_ereport(
                    PG_ERROR,
                    POLICY_UNSUPPORTED,
                    &format!("\"{rname}\" has no date or timestamp column to age its parts by"),
                    Some(
                        "Declare a NOT NULL date or timestamp column, or name one of the time columns of the table.",
                    ),
                );
            }
            let resolved_name: *const c_char = if !name_ptr.is_null() {
                name_ptr
            } else {
                let att0 = *(*store).leaf_attno.add(leaf0 as usize);
                let mut ni = CTierPgOp {
                    rel,
                    n0: c_int::from(att0),
                    ..Default::default()
                };
                sift_tier_pg_info(2, &mut ni);
                ni.s0
            };
            let mut col_op = CTierPgOp {
                rel,
                s0: resolved_name,
                ..Default::default()
            };
            let st2 = sift_tier_pg_op_try(24, &mut col_op, &mut eb);
            if st2 != sift_abi::SiftStatus::Ok {
                return Err(crate::f2::storage::common::err_from_buf(st2, &eb));
            }
            let attno = col_op.n0 as i16;
            let notnull = col_op.b0;
            let quoted = col_op.s1;
            let mut clock: i64 = 0;
            let mut horizon: u64 = 0;
            let slot = pg_try(move || {
                crate::f2::storage::tier::policy::sift_tier_time_slot(rel, store, resolved_name)
            })?;
            let cname = if resolved_name.is_null() {
                ""
            } else {
                { CStr::from_ptr(resolved_name) }.to_str().unwrap_or("")
            };
            if attno == 0 || slot < 0 {
                return pg_ereport(
                    PG_ERROR,
                    POLICY_INVALID_PARAMETER,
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
                    { CStr::from_ptr(quoted) }.to_str().unwrap_or(cname)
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
            let st3 = sift_vac_drop_clock_horizon(
                rel,
                store,
                slot,
                cutoff,
                &mut clock,
                &mut horizon,
                &mut eb,
            );
            if st3 != sift_abi::SiftStatus::Ok {
                return Err(crate::f2::storage::common::err_from_buf(st3, &eb));
            }
            let unit = (*store).time_unit[slot as usize];
            let cut = crate::f2::storage::compact::core::sift_drop_cutoff_units(clock, unit);
            let r = pg_try(move || {
                let res = crate::storage::compact::runner::drop_api::sift_f2_drop_parts_before_rs(
                    rel, store, slot, cut, horizon,
                );
                if res.parts_dropped > 0 {
                    sift_derived_request_for_base(rel);
                }
                sift_vac_rel_close_nolock(rel);
                res
            })?;
            *out = r;
            Ok(())
        });
    }
}
