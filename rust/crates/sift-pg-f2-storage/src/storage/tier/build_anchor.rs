use crate::f2::consts::{SIFT_TIER_E_CORRUPT, SIFT_TIER_E_MISMATCH, SIFT_TIER_E_NOT_FOUND, SIFT_TIER_OK};
use crate::f2::storage::abi::base::CRelFileLocator;
use crate::f2::storage::abi::consts::SIFT_TIER_FETCH_BATCH;
use crate::f2::storage::abi::structs::{CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::{corrupt_err, oom_err};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT};
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
const TIER_REF_SIZE: usize = 96;
use crate::f2::storage::abi::consts::PART_ENTRY_SIZE;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CColDeltaAnchor {
    pub raw: [u8; 32],
}
const _: () = assert!(core::mem::size_of::<CColDeltaAnchor>() == 32);
use crate::f2::storage::build::hooks::sift_f2d_mf_read_parts_try;
use crate::f2::storage::build::metadata_hooks::sift_f2d_mf_read_all_entries_try;
use crate::f2::storage::root::stor::{
    sift_f2d_anchor_lru_evict, sift_f2d_anchor_lru_get, sift_f2d_anchor_lru_put, sift_f2d_tier_check_one_try,
    sift_f2d_tier_host_pf_open_try, sift_f2d_tier_host_prime_try, sift_f2d_tier_host_read_try, sift_f2d_tier_raise_try,
    sift_f2d_tier_refs_try, sift_f2d_tier_release_one_try, sift_r3_pf_tier_host_open_try,
};
/* ---- 3. tier/check.c + tier/host.c ---- */
#[inline]
fn tier_is_damage(st: c_int) -> bool {
    st == SIFT_TIER_E_NOT_FOUND || st == SIFT_TIER_E_MISMATCH || st == SIFT_TIER_E_CORRUPT
}
pub unsafe extern "C" fn sift_tier_check_remote(p_0: *mut HostRel) {
    unsafe { pg_result(p_0, || sift_rs_tier_check_remote(&*p_0)) };
}
pub unsafe fn sift_rs_tier_check_remote(rel: &HostRel) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut nents: c_int = 0;
        let mut ents = ptr::null_mut();
        sift_f2d_mf_read_all_entries_try(rel, &mut nents, &mut ents)?;
        let refs = sift_f2d_tier_refs_try(rel)?;
        let mut msg: [c_char; 256] = [0; 256];
        for i in 0..(nents.max(0) as usize) {
            let entry = (ents.cast::<u8>().add(i * PART_ENTRY_SIZE)).cast();
            let mut np: c_int = 0;
            let mut parts = ptr::null_mut();
            sift_f2d_mf_read_parts_try(rel, entry, &mut np, &mut parts)?;
            for p in 0..(np.max(0) as usize) {
                let desc = &*parts.cast::<CSiftPartDesc>().add(p);
                if (desc.ext_flags & SIFT_PART_EXT_REMOTE) == 0 {
                    continue;
                }
                let pgen = desc.part_gen;
                let Ok(pos) = refs.binary_search_by_key(&pgen, |r| r.part_gen) else {
                    return Err(corrupt_err(format!(
                        "Part {pgen} is in object storage and the tier directory has no ref for it."
                    )));
                };
                let tst = sift_f2d_tier_check_one_try(rel, &refs[pos], &mut msg)?;
                if tier_is_damage(tst) {
                    let m = core::ffi::CStr::from_ptr(msg.as_ptr()).to_str().unwrap_or("damaged object");
                    return Err(corrupt_err(format!("Part {pgen}: its object in the store is not sound: {m}.")));
                }
                if tst != SIFT_TIER_OK {
                    sift_f2d_tier_raise_try(
                        tst,
                        core::ffi::CStr::from_ptr(msg.as_ptr()),
                        c"cannot check a part in object storage",
                    )?;
                }
            }
        }
        let _ = (TIER_REF_SIZE, SIFT_TIER_FETCH_BATCH, oom_err);
        Ok(())
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_host_open(
    p_0: *mut HostRel,
    p_1: *const CSiftPartDesc,
    p_2: *mut *mut c_char,
    p_3: *mut u32,
    p_4: *mut *mut sift_abi::handles::SiftTierRemote,
) {
    unsafe {
        pg_result(p_0, || {
            let (image, len, remote, _) = sift_r3_pf_tier_host_open_try(&*p_0, (*p_1).part_gen)?;
            *p_2 = image;
            *p_3 = len;
            *p_4 = remote.cast();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_tier_host_prime(p_0: *mut HostRel, p_1: *const *const CSiftPartDesc, p_2: c_int) {
    unsafe {
        pg_result(p_0, || {
            use crate::f2::storage::abi::consts::SIFT_TIER_FETCH_BATCH;
            let n = p_2;
            if n < 0 || n as usize > SIFT_TIER_FETCH_BATCH {
                return Err(crate::f2::storage::common::invalid_err(format!(
                    "sift: {n} parts to prime, at most {SIFT_TIER_FETCH_BATCH}"
                )));
            }
            sift_f2d_tier_host_prime_try(&*p_0, sift_pg_base::guard::opt_slice(p_1.cast(), n as usize))
        })
    }
}
pub unsafe fn sift_tier_host_pf_open(p_0: &HostRel, p_1: *mut sift_abi::handles::SiftTierRemote) -> *mut c_void {
    unsafe {
        let Some(remote) = p_1.as_ref() else { return ptr::null_mut() };
        pg_result_out(p_0.as_ptr(), ptr::null_mut(), |out| {
            *out = sift_f2d_tier_host_pf_open_try(p_0, remote)?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_host_read(
    p_0: *mut HostRel,
    p_1: *mut sift_abi::handles::SiftTierRemote,
    p_2: u64,
    p_3: u64,
    p_4: *mut c_void,
) {
    unsafe {
        pg_result(p_0, || {
            sift_f2d_tier_host_read_try(&*p_0, &*p_1, p_2, sift_pg_base::guard::opt_slice_mut(p_4.cast(), p_3 as usize))
        })
    }
}
pub unsafe fn sift_tier_release_extents(
    rel: &HostRel,
    part_id: u64,
    parts: &[CSiftPartDesc],
    gens: &[u64],
    dropped: bool,
) -> Result<sift_pg_core::sys::root::extent::SiftExtVec, sift_host::SiftError> {
    let mut by_gen: Vec<_> = parts.iter().collect();
    by_gen.sort_unstable_by_key(|p| p.part_gen);
    let mut checked = false;
    let mut released = crate::storage::compact::Released::default();
    for &g in gens {
        let Ok(pos) = by_gen.binary_search_by_key(&g, |p| p.part_gen) else { continue };
        let part = by_gen[pos];
        if !dropped
            && (part.ext_flags & SIFT_PART_EXT_REMOTE != 0 || part.flags & SIFT_PART_FLAG_PACKED_SLOT as u16 != 0)
        {
            continue;
        }
        unsafe {
            sift_f2d_tier_release_one_try(rel, part_id as u32, part, dropped, &mut checked, &mut released)?;
        }
    }
    Ok(released)
}
/* ---- 4. core/f2/manifest/anchor.c ---- */
pub fn sift_mf_anchor_evict() -> bool {
    sift_f2d_anchor_lru_evict()
}
pub unsafe fn sift_mf_anchor_get(
    loc: *const CRelFileLocator,
    entry: *const CSiftPartitionEntry,
    out: *mut CColDeltaAnchor,
) -> bool {
    unsafe {
        let ent = &*entry.cast::<CSiftPartitionEntry>();
        let Some(anchor) = sift_f2d_anchor_lru_get(&*loc, ent.part_id, ent.manifest_gen, ent.manifest_blk) else {
            return false;
        };
        out.write(anchor);
        true
    }
}
pub unsafe fn sift_mf_anchor_put(
    loc: *const CRelFileLocator,
    entry: *const CSiftPartitionEntry,
    a: CColDeltaAnchor,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ent = &*entry.cast::<CSiftPartitionEntry>();
        if ent.manifest_gen == 0 {
            return Ok(());
        }
        sift_f2d_anchor_lru_put(&*loc, ent.part_id, ent.manifest_gen, ent.manifest_blk, &a)
    }
}
