use super::{CTierPgOp, tier_op_c};
use crate::f2::manifest::mf::io::CSiftManifestEdit;
use crate::f2::storage::abi::consts::SIFT_COMPACT_TRY_JOIN;
use crate::f2::storage::abi::structs::CSiftCompactCut;
use crate::f2::storage::abi::{SIFT_PARTENTRY_HAS_COL_DELTA, sift_f2_pg_next_full_xid};
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::runner::pg_try::{part_has_col_delta, pg_try};
use crate::f2::storage::root::pg_prims::sift_f2_pg_check_interrupts_try;
use crate::f2::storage::tier::obj::SiftTierObjC;
use crate::f2::storage::tier::upload::CTierObj;
use crate::host::{sift_cache_create_context_in, sift_derived_request_for_base, sift_wal_snapshot_conflict};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CTierSrc {
    pub len: u64,
    pub read: Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_void)>,
    pub arg: *mut c_void,
}
impl CTierSrc {
    pub(crate) const EMPTY: Self = Self { len: 0, read: None, arg: ptr::null_mut() };
    /// # Safety
    /// `self.read` reads this range with `self.arg`.
    pub(crate) unsafe fn fill(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        sift_pg_base::host_result!(sift_f2_pg_check_interrupts_try())?;
        let Some(read) = self.read else {
            return Ok(());
        };
        let (arg, len, dst) = (self.arg, dst.len() as u64, dst.as_mut_ptr());
        // SAFETY: the caller promises a source that reads the range; the target is borrowed exclusively.
        unsafe { pg_try(move || read(arg, off, len, dst.cast())) }
    }
}
unsafe extern "C" fn pf_slot_cb_cleanup(arg: *mut c_void) {
    unsafe {
        let slot = arg.cast::<*mut crate::f2::storage::tier::prefetch::RustTierPrefetch>();
        if !(*slot).is_null() {
            crate::f2::storage::tier::prefetch::sift_tier_pf_close(*slot);
            *slot = ptr::null_mut();
        }
    }
}
unsafe extern "C" {
    fn pg_strong_random(buf: *mut u8, len: usize) -> bool;
}
pub(crate) unsafe fn sift_r3_tier_pf_register_cb(
    owner_cx: *mut sift_abi::HostMemCtx,
    pf_slot: *mut *mut c_void,
) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::f2::storage::col_delta::sift_host_mcxt_register_cb(owner_cx, pf_slot_cb_cleanup, pf_slot.cast(), err)
    })
}
pub(crate) unsafe fn sift_r3_tier_host_pf_open_try(
    rel: *mut HostRel,
    remote: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    unsafe { pg_try(move || crate::f2::storage::tier::build_anchor::sift_tier_host_pf_open(rel, remote.cast()).cast()) }
}
pub(crate) unsafe fn sift_r3_tier_obj_digest_try(
    obj: *mut CTierObj,
    crc: *mut u32,
    sha: *mut u8,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::tier::obj::sift_tier_obj_digest(obj.cast::<SiftTierObjC>(), crc, sha);
        })
    }
}
pub(crate) fn dispatch_tier_op(op: c_int, a: &mut CTierPgOp) -> Result<(), SiftError> {
    unsafe {
        match op {
            1..=5 | 7 | 8 | 10 | 22 | 24 | 25 | 27 => tier_op_c(op, a),
            11 if a.n0 != 0 && a.n0 != 1 => tier_op_c(op, a),
            6 => {
                let parent = a.p1;
                a.p0 = pg_try(move || sift_cache_create_context_in(parent.cast(), c"sift cache tier policy".as_ptr()))?
                    .cast();
                Ok(())
            }
            26 => {
                let mut v = 0u64;
                let vp = &raw mut v;
                a.b0 = pg_try(move || pg_strong_random(vp.cast(), 8))?;
                a.u0 = v;
                Ok(())
            }
            23 => {
                let rel = a.rel;
                a.b0 = pg_try(move || crate::host::sift_tbl_check_publication(rel))?;
                Ok(())
            }
            9 => super::tier_op_manifest_refs(a),
            _ => dispatch_tier_op_rs(op, a),
        }
    }
}
fn dispatch_tier_op_rs(op: c_int, a: &mut CTierPgOp) -> Result<(), SiftError> {
    let ap: *mut CTierPgOp = a;
    unsafe {
        pg_try(move || {
            let a = &mut *ap;
            match op {
                11 => {
                    if a.n0 == 0 {
                        crate::f2::storage::tier::build_anchor::sift_tier_lock_part(a.rel, a.u0);
                    } else {
                        a.b0 = crate::f2::storage::tier::build_anchor::sift_tier_lock_compaction(a.rel, a.u0);
                    }
                }
                12 => {
                    let e_ref = &*a.e;
                    let anc = if (e_ref.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0 {
                        crate::f2::manifest::mf::rt_parts::sift_manifest_read_col_delta(a.rel, a.e.cast())
                    } else {
                        sift_pg_base::zero::FromZeros::new_zeroed()
                    };
                    a.b0 = crate::f2::storage::compact::core::sift_drop_time_dirty((&raw const anc).cast(), a.n0);
                }
                13 => {
                    let part_id = (&*a.e).part_id;
                    let mut rel_ext = ptr::null_mut();
                    let mut nrel = crate::f2::storage::tier::build_anchor::sift_tier_release_extents(
                        a.rel,
                        part_id,
                        a.p0,
                        a.n0,
                        a.p1.cast(),
                        a.n1,
                        a.b0,
                        &mut rel_ext,
                    );
                    if a.b0 && a.n1 > 0 {
                        nrel = crate::f2::storage::compact::runner::drop_api::sift_drop_wide_extents(
                            a.rel,
                            a.store,
                            part_id as u32,
                            a.p0.cast(),
                            a.n0,
                            a.p1.cast(),
                            a.n1,
                            &mut rel_ext,
                            nrel,
                        );
                    }
                    a.p2 = rel_ext.cast();
                    a.n2 = nrel;
                }
                14 => {
                    crate::f2::storage::compact::runner::drop_api::sift_drop_clear_vm(
                        a.rel,
                        a.p0.cast(),
                        a.n0,
                        a.p1.cast(),
                        a.n1,
                    );
                    let _ = sift_wal_snapshot_conflict(a.rel, INVALID_BLOCK_NUMBER, sift_f2_pg_next_full_xid());
                }
                15 => {
                    let ed = CSiftManifestEdit {
                        part_id: a.u0,
                        key_lo: a.p0.cast(),
                        drop_gens: a.p1.cast(),
                        ndrop: a.n0,
                        update_parts: a.p2.cast(),
                        nupdate: a.n1,
                        set_tier: if a.b0 { a.p3.cast() } else { ptr::null() },
                        nset_tier: if a.b0 { a.n2 } else { 0 },
                        drop_tier_gens: if a.b1 { a.p3.cast() } else { ptr::null() },
                        ndrop_tier: if a.b1 { a.n2 } else { 0 },
                        release: a.s0.cast(),
                        nrelease: a.i0 as c_int,
                        ..Default::default()
                    };
                    let _ = crate::f2::manifest::mf::rt_write::sift_manifest_commit(a.rel, &ed);
                    if a.b2 {
                        sift_derived_request_for_base(a.rel.cast());
                    }
                }
                16 => {
                    let e_ref = &*a.e;
                    let store_ref = &*a.store;
                    let mut res: CSiftCompactResult = sift_pg_base::zero::FromZeros::new_zeroed();
                    let cut = CSiftCompactCut { slot: a.n1, at: a.i0, ..sift_pg_base::zero::FromZeros::new_zeroed() };
                    let _ = crate::f2::storage::compact::runner::compact_api::sift_partition_compact_opts(
                        a.rel,
                        e_ref.part_id,
                        e_ref.key_lo.as_ptr(),
                        a.p0.cast(),
                        a.n0,
                        &raw const store_ref.spec,
                        cut,
                        a.u0,
                        SIFT_COMPACT_TRY_JOIN,
                        false,
                        a.b0,
                        false,
                        &mut res,
                    );
                }
                17 => {
                    let part_id = (&*a.e).part_id as u32;
                    a.p0 = crate::f2::storage::part::base::api::sift_part_open_desc(a.rel, a.d.cast(), part_id).cast();
                }
                18 => {
                    a.b0 = crate::f2::storage::root::trampolines::sift_f2_exc_has_wide_blob(a.rel, a.part);
                }
                19 => {
                    a.b0 = part_has_col_delta(a.rel, a.e);
                }
                20 => {
                    a.b0 = crate::host::sift_tbl_decoded(a.rel);
                }
                21 => {
                    a.p0 = crate::f2::storage::store::sift_f2_store_open(a.rel).cast();
                }
                _ => {}
            }
        })
    }
}
