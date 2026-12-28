pub use crate::abi::consts::{PG_ERROR, PG_LOG, PG_WARNING};
use crate::c::sift_host_free;
use crate::f2::storage::abi::structs::{
    CSiftF2Store, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2::storage::col_delta::run_pg_out;
use crate::f2::storage::compact::runner::pg_try::pg_try;
use crate::f2::storage::root::rel::meta_ops::sift_col_meta_read;
use crate::f2::storage::tier::misc::{
    RefsCacheFindArgs, refs_cache_find, refs_cache_forget, refs_cache_get, refs_cache_put,
};
use crate::f2::storage::tier::obj::SiftTierPartRefC;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
pub use sift_abi::pg::DEBUG1 as PG_DEBUG1;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_tier::policy::compute_cutoff;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use std::ffi::CString;
pub const fn pg_errcode(s: &[u8; 5]) -> c_int {
    crate::abi::consts::pg_sqlstate(s) as i32
}
pub const POLICY_UNSUPPORTED: c_int =
    sift_pg_base::abi::consts::ERRCODE_FEATURE_NOT_SUPPORTED as i32;
pub const ERRCODE_INVALID_AUTH: c_int = pg_errcode(b"28000");
pub const POLICY_INVALID_PARAMETER: c_int = pg_errcode(b"22023");
pub const ERRCODE_DATA_CORRUPTED: c_int = pg_errcode(b"XX001");
pub use sift_pg_base::abi::consts_shared::ERRCODE_UNDEFINED_OBJECT;
pub const ERRCODE_IO_ERROR: c_int = pg_errcode(b"58030");
pub const POLICY_INSUFFICIENT_PRIVILEGE: c_int = pg_errcode(b"42501");
pub use crate::f2::consts::WRONG_OBJECT_SQLSTATE;
pub const POLICY_DATETIME_RANGE: c_int = pg_errcode(b"22008");
pub const ERRCODE_PREREQ_STATE: c_int = pg_errcode(b"55000");
pub const ERRCODE_LOCK_NOT_AVAIL: c_int = pg_errcode(b"55P03");
pub const ERRCODE_SYSTEM_ERROR: c_int = pg_errcode(b"58000");
pub const ERRCODE_NOT_NULL: c_int = pg_errcode(b"23502");
/// C-ABI mirror of `SiftTierPolicy` (`src/col/f2/tier/ffi.h`, 56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTierPolicy {
    pub policy_id: u32,
    pub _pad0: u32,
    pub uri: *mut c_char,
    pub endpoint: *mut c_char,
    pub move_after_us: i64,
    pub cache_mb: u32,
    pub _pad1: u32,
    pub scope_id: u64,
    pub db_oid: u32,
    pub _pad2: u32,
}
sift_pg_base::from_zeros!(CSiftTierPolicy);
impl Default for CSiftTierPolicy {
    fn default() -> Self {
        FromZeros::new_zeroed()
    }
}
pub use sift_pg_table::types::CSiftTtlPolicy;
/// C-ABI mirror of `SiftTierPolicyRow` (`src/col/f2/tier/ffi.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTierPolicyRow {
    pub relid: u32,
    pub _pad0: u32,
    pub uri: *mut c_char,
    pub scope_id: u64,
}
/// C-ABI mirror of `SiftTierPgOp` in `src/host_pg/f2_tier_pg.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierPgOp {
    pub rel: *mut HostRel,
    pub store: *mut CSiftF2Store,
    pub e: *const CSiftPartitionEntry,
    pub d: *const CSiftPartDesc,
    pub part: *const CSiftPart,
    pub p0: *mut c_void,
    pub p1: *mut c_void,
    pub p2: *mut c_void,
    pub p3: *mut c_void,
    pub s0: *const c_char,
    pub s1: *const c_char,
    pub u0: u64,
    pub u1: u64,
    pub u2: u64,
    pub i0: i64,
    pub i1: i64,
    pub n0: c_int,
    pub n1: c_int,
    pub n2: c_int,
    pub b0: bool,
    pub b1: bool,
    pub b2: bool,
    pub _pad0: u8,
}
sift_pg_base::from_zeros!(CTierPgOp);
impl Default for CTierPgOp {
    fn default() -> Self {
        FromZeros::new_zeroed()
    }
}
pub use crate::f2::storage::abi::sift_tier_phase_visit;
unsafe extern "C" {
    pub fn sift_tier_pg_op_try(op: c_int, a: *mut CTierPgOp, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_tier_pg_info(op: c_int, a: *mut CTierPgOp);
}
pub fn tier_op_c(op: c_int, a: &mut CTierPgOp) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    let st = unsafe { sift_tier_pg_op_try(op, a, &mut eb) };
    sift_pg_base::pg::error::check_status(st, &eb)?;
    Ok(())
}

pub fn tier_op_manifest_refs(a: &mut CTierPgOp) -> Result<(), SiftError> {
    let ap: *mut CTierPgOp = a;
    unsafe {
        pg_try(move || {
            let a = &mut *ap;
            let meta = sift_col_meta_read(a.rel);
            a.u0 = u64::from(meta.ntier_parts);
            a.u1 = meta.tier_dir_gen;
            a.u2 = meta.common.ro_compat_flags;
            a.i0 = meta.common.compat_flags as i64;
            if a.n0 == 1 {
                a.p0 = crate::f2::manifest::mf::rt_parts::sift_manifest_read_tier(
                    a.rel, &meta, &mut a.n1,
                )
                .cast();
            } else if a.n0 == 2 {
                a.u0 = a.i1 as u64;
                a.b0 = crate::f2::manifest::mf::rt_parts::sift_manifest_find_tier(
                    a.rel,
                    &meta,
                    a.u0,
                    a.p0.cast(),
                    a.p1.cast(),
                );
            } else if a.n0 == 3 {
                a.n1 = crate::f2::manifest::mf::rt_parts::sift_manifest_find_tier_batch(
                    a.rel,
                    &meta,
                    a.p0.cast(),
                    a.n1,
                    a.p1.cast(),
                    a.p2.cast(),
                    ptr::null_mut(),
                );
            }
        })
    }
}
pub fn pg_ereport(
    level: c_int,
    code: c_int,
    msg: &str,
    hint: Option<&str>,
) -> Result<(), SiftError> {
    let m = CString::new(msg).unwrap_or_default();
    let h = hint.map(|s| CString::new(s).unwrap_or_default());
    let mut op = CTierPgOp {
        n0: level,
        n1: code,
        s0: m.as_ptr(),
        s1: h.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
        ..Default::default()
    };
    tier_op_c(8, &mut op)
}
pub fn policy_row_by_relid(relid: u32, out: &mut CSiftTierPolicy) -> Result<bool, SiftError> {
    let mut op = CTierPgOp {
        p0: core::ptr::from_mut(out).cast(),
        u0: u64::from(relid),
        b0: false,
        ..Default::default()
    };
    tier_op_c(1, &mut op)?;
    Ok(op.b1)
}
pub fn policy_row_by_id(policy_id: u32, out: &mut CSiftTierPolicy) -> Result<bool, SiftError> {
    let mut op = CTierPgOp {
        p0: core::ptr::from_mut(out).cast(),
        u0: u64::from(policy_id),
        b0: true,
        ..Default::default()
    };
    tier_op_c(1, &mut op)?;
    Ok(op.b1)
}
pub unsafe fn sift_tier_policy_of(rel: *mut HostRel, out: &mut CSiftTierPolicy) -> bool {
    run_pg_out(rel, false, || {
        let mut info = CTierPgOp {
            rel,
            ..Default::default()
        };
        unsafe { sift_tier_pg_info(1, &mut info) };
        policy_row_by_relid(info.u0 as u32, &mut *out)
    })
}
pub unsafe fn sift_ttl_policy_of(rel: *mut HostRel, out: *mut CSiftTtlPolicy) -> bool {
    run_pg_out(rel, false, || {
        let mut op = CTierPgOp {
            rel,
            p0: out.cast(),
            ..Default::default()
        };
        tier_op_c(2, &mut op)?;
        Ok(op.b1)
    })
}
pub unsafe extern "C" fn sift_tier_refs_forget(locator: *const CRelFileLocator) {
    if let Some(loc) = unsafe { locator.as_ref() } {
        refs_cache_forget(loc.spc_oid, loc.db_oid, loc.rel_number, false);
    }
}
pub fn rel_refs_header(rel: *mut HostRel) -> Result<(u32, u32, u32, usize, u64), SiftError> {
    let mut ri = CTierPgOp {
        rel,
        ..Default::default()
    };
    unsafe { sift_tier_pg_info(1, &mut ri) };
    let (spc, db, rnum) = ((ri.u2 >> 32) as u32, ri.u2 as u32, ri.u1 as u32);
    let mut mo = CTierPgOp {
        rel,
        n0: 0,
        ..Default::default()
    };
    tier_op_manifest_refs(&mut mo)?;
    Ok((spc, db, rnum, mo.u0 as usize, mo.u1))
}
pub unsafe fn tier_refs_impl(
    rel: *mut HostRel,
    n_out: *mut c_int,
) -> Result<*const SiftTierPartRefC, SiftError> {
    unsafe {
        let (spc, db, rnum, n, ver) = rel_refs_header(rel)?;
        *n_out = n as i32;
        if n == 0 {
            return Ok(ptr::null());
        }
        let hit = refs_cache_get(spc, db, rnum, ver, n);
        if !hit.is_null() {
            return Ok(hit);
        }
        let mut ro = CTierPgOp {
            rel,
            n0: 1,
            ..Default::default()
        };
        tier_op_manifest_refs(&mut ro)?;
        let got_n = ro.n1.max(0) as usize;
        *n_out = ro.n1;
        let slice = crate::guard::opt_slice(ro.p0.cast::<SiftTierPartRefC>(), got_n);
        let cached = refs_cache_put(spc, db, rnum, ro.u1, slice);
        if !ro.p0.is_null() {
            sift_host_free(ro.p0);
        }
        Ok(cached)
    }
}
pub unsafe extern "C" fn sift_tier_refs(
    rel: *mut HostRel,
    n: *mut c_int,
) -> *const SiftTierPartRefC {
    run_pg_out(rel, ptr::null(), || unsafe { tier_refs_impl(rel, n) })
}
pub unsafe extern "C" fn sift_tier_ref_find(
    rel: *mut HostRel,
    part_gen: u64,
    out: *mut SiftTierPartRefC,
) -> bool {
    unsafe {
        run_pg_out(rel, false, || {
            let (spc, db, rnum, n, ver) = rel_refs_header(rel)?;
            if n == 0 {
                return Ok(false);
            }
            let mut r_arr: [SiftTierPartRefC; 1] = [FromZeros::new_zeroed()];
            let mut f_arr = [false];
            if refs_cache_find(RefsCacheFindArgs {
                spc,
                db,
                rel: rnum,
                dir_gen: ver,
                n,
                part_gens: &[part_gen],
                refs_out: &mut r_arr,
                found_out: &mut f_arr,
            })
            .is_some()
            {
                if f_arr[0] {
                    *out = r_arr[0];
                }
                return Ok(f_arr[0]);
            }
            let mut fo = CTierPgOp {
                rel,
                n0: 2,
                i1: part_gen as i64,
                p0: out.cast(),
                p1: ptr::null_mut(),
                ..Default::default()
            };
            tier_op_manifest_refs(&mut fo)?;
            Ok(fo.b0)
        })
    }
}
pub unsafe fn sift_tier_ref_find_batch(
    rel: *mut HostRel,
    part_gens: *const u64,
    n: c_int,
    out: *mut SiftTierPartRefC,
    found: *mut bool,
) -> c_int {
    unsafe {
        run_pg_out(rel, 0, || {
            if n <= 0 {
                return Ok(0);
            }
            let nu = n as usize;
            let (spc, db, rnum, cnt, ver) = rel_refs_header(rel)?;
            if cnt == 0 {
                ptr::write_bytes(found, 0, nu);
                return Ok(0);
            }
            let (gens_sl, out_sl, f_sl) = (
                crate::guard::opt_slice(part_gens, nu),
                crate::guard::opt_slice_mut(out, nu),
                crate::guard::opt_slice_mut(found, nu),
            );
            if let Some(nf) = refs_cache_find(RefsCacheFindArgs {
                spc,
                db,
                rel: rnum,
                dir_gen: ver,
                n: cnt,
                part_gens: gens_sl,
                refs_out: out_sl,
                found_out: f_sl,
            }) {
                return Ok(nf as i32);
            }
            let mut fo = CTierPgOp {
                rel,
                n0: 3,
                p0: part_gens.cast_mut().cast(),
                n1: n,
                p1: out.cast(),
                p2: found.cast(),
                ..Default::default()
            };
            tier_op_manifest_refs(&mut fo)?;
            Ok(fo.n1)
        })
    }
}
pub unsafe fn sift_tier_time_slot(
    rel: *mut HostRel,
    store: *const CSiftF2Store,
    col: *const c_char,
) -> c_int {
    unsafe {
        if rel.is_null() || store.is_null() || col.is_null() {
            return -1;
        }
        let st = &*store;
        let want = CStr::from_ptr(col).to_bytes();
        for s in 0..2usize {
            let leaf = st.spec.time_cols[s] - 1;
            let attno = if leaf >= 0 {
                *st.leaf_attno.add(leaf as usize)
            } else {
                0
            };
            if attno > 0 {
                let mut op = CTierPgOp {
                    rel,
                    n0: c_int::from(attno),
                    ..Default::default()
                };
                sift_tier_pg_info(2, &mut op);
                if !op.s0.is_null() && CStr::from_ptr(op.s0).to_bytes() == want {
                    return s as i32;
                }
            }
        }
        -1
    }
}
pub unsafe extern "C" fn sift_tier_cutoff(
    store: *const CSiftF2Store,
    slot: c_int,
    now: i64,
    span_us: i64,
) -> i64 {
    let unit = unsafe { (*store).time_unit[slot as usize] };
    compute_cutoff(now, span_us, unit)
}
