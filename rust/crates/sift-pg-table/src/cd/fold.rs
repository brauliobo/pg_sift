use crate::cd::gc_orch::{
    CdfoFoldGensCollectRsArgs, cdfo_fold_gens_collect_rs, cdfo_gc_run_rs, cdfo_min_xid_rs,
};
use core::ffi::{c_int, c_void};
use sift_pg_base::host_result;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CFoldDensity {
    pub part_gen: u64,
    pub bytes: u64,
    pub patches: u64,
    pub remaps: u64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaGc {
    pub gone: bool,
    pub bytes_written: u64,
}
sift_pg_base::from_zeros!(CSiftColDeltaGc);
pub unsafe fn sift_rs_cdfo_sort_density(rank: *mut CFoldDensity, n: c_int) {
    if rank.is_null() || n <= 1 {
        return;
    }
    let slice = unsafe { core::slice::from_raw_parts_mut(rank, n as usize) };
    sift_host::sort::sort_unstable_by(&mut slice[..], &mut |x, y| {
        let left = (x.patches as f64) * (y.bytes as f64);
        let right = (y.patches as f64) * (x.bytes as f64);
        if left != right {
            if left > right {
                core::cmp::Ordering::Less
            } else {
                core::cmp::Ordering::Greater
            }
        } else if x.remaps != y.remaps {
            y.remaps.cmp(&x.remaps)
        } else {
            x.part_gen.cmp(&y.part_gen)
        }
    });
}
pub unsafe fn sift_rs_col_delta_gc(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    oldest_fx: u64,
    out: *mut CSiftColDeltaGc,
) -> Result<(), sift_host::SiftError> {
    unsafe { host_result!(cdfo_gc_run_rs(rel, part_id, key_lo, oldest_fx, out)) }?;
    Ok(())
}
pub unsafe fn sift_rs_col_delta_min_xid(
    rel: *mut sift_abi::HostRel,
    entry: *const c_void,
    out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe { cdfo_min_xid_rs(rel, entry, out) }?;
    Ok(())
}
#[derive(Debug)]
pub struct SiftRsColDeltaFoldGensArgs {
    pub rel: *mut sift_abi::HostRel,
    pub entry: *const c_void,
    pub parts: *const c_void,
    pub nparts: c_int,
    pub horizon: u64,
    pub fold_short: bool,
    pub gens: *mut u64,
    pub ngens: c_int,
    pub out_ngens: *mut c_int,
}
pub unsafe fn sift_rs_col_delta_fold_gens(
    SiftRsColDeltaFoldGensArgs {
        rel,
        entry,
        parts,
        nparts,
        horizon,
        fold_short,
        gens,
        ngens,
        out_ngens,
    }: SiftRsColDeltaFoldGensArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut rank = core::ptr::null_mut();
        let mut nrank: c_int = 0;
        cdfo_fold_gens_collect_rs(CdfoFoldGensCollectRsArgs {
            rel,
            entry,
            parts,
            np: nparts,
            hz_u64: horizon,
            fs: fold_short,
            orank: &mut rank,
            onr: &mut nrank,
        })?;
        let mut cur_n = ngens;
        if !rank.is_null() && nrank > 0 {
            sift_rs_cdfo_sort_density(rank, nrank);
            let slice = core::slice::from_raw_parts(rank, nrank as usize);
            let mut listed: std::collections::HashSet<u64> = std::collections::HashSet::new();
            for k in 0..ngens.max(0) {
                listed.insert(*gens.add(k as usize));
            }
            for d in slice {
                if (d.patches != 0 || d.remaps != 0) && listed.insert(d.part_gen) {
                    *gens.add(cur_n as usize) = d.part_gen;
                    cur_n += 1;
                }
            }
            crate::c::sift_host_free(rank);
        }
        *out_ngens = cur_n;
        Ok(())
    }
}
