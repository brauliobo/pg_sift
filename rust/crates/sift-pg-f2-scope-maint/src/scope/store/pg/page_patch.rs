use super::storage;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePairMapC};
use crate::scope::store::abi::{CF2ScopeFuse, CFuseScope};
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::pairs_probe::CSiftScopePartMapEntry;
use crate::scope::store::pg::part_manifest::sift_pg_part_open_desc;
use crate::scope::store::pg::phase_stats::sift_pg_dsa_get_addr;
use crate::scope::store::structs::CScopeSlot;
use core::mem::size_of;
use sift_abi::HostRel;
pub(crate) use sift_f2_scope_store::store_pg_page_patch_records::BuildRange;
use sift_f2_scope_store::store_pg_page_patch_records::PartHeaderData;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
const _: () = assert!(size_of::<PartHeaderData>() == 104);
const _: () = assert!(size_of::<BuildRange>() == 48);
#[repr(C)]
pub(crate) struct BuildRangeOut {
    has_part: bool,
    _pad0: [u8; 3],
    nparts: i32,
    desc: CSiftPartDesc,
    parts_dp: u64,
    dels_dp: u64,
    parts_cap: usize,
    dels_cap: usize,
    ndels: i32,
    _pad1: u32,
}
sift_pg_base::pg_plain_fns! {
    #[cfg_attr(not(feature = "testing"), allow(dead_code))] pub(crate) sift_pg_fast_flip_verify_crc(rel: *mut HostRel, blk: u32, part_gen: u64, expect_len: u64) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| storage::sift_f2s_pg_mem_allocset_create(rel.cast(), u64::from(blk), part_gen, expect_len, err,));
}
/* ---- Fused Scope Check / Pck2 Diff / Pair-Pages FileSet ---- */
pub(crate) unsafe fn sift_pg_fuse_scope_check(
    fz_raw: *mut CF2ScopeFuse,
    store: *mut sift_pg_table::types::CSiftF2Store,
    s_idx: i32,
    ranges_raw: *const BuildRange,
    rout_raw: *const BuildRangeOut,
    nranges: i32,
    conc: bool,
    held_out: &mut bool,
    pl_io: &mut *mut CSiftScopePartMapEntry,
    npl_io: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *held_out = false;
        let fz = &*fz_raw;
        let h = fz.h;
        let fs = h.add(1).cast::<CFuseScope>().add(s_idx as usize);
        let plcx = crate::scope::store::pg::pg_cur_mcxt();
        let (scx, prev) =
            crate::scope::store::pg::pg_mcxt_enter(sift_pg_base::pg::context(plcx), c"sift scope fused par check")?;
        let res: Result<(), sift_host::SiftError> = (|| {
            let mut cfg = CScopeCfgFull::default();
            let mut pm = crate::scope::store::pg::bridge::sift_pg_fuse_pm_view(h.cast(), &*fs)?;
            crate::scope::store::pg::pg_try_copy(|| {
                crate::scope::store::build_fused_rt::sift_f2s_fuse_cfg(
                    sift_pg_base::pg::held(fz.index),
                    &*store.cast(),
                    &*fs,
                    &(*fs).maps,
                    &mut cfg,
                );
            })?;
            pm.from_btree &= !conc;
            let ranges = ranges_raw;
            let rout = rout_raw;
            let mut nest = 0i32;
            for ro in sift_pg_base::guard::opt_slice(rout, nranges.max(0) as usize) {
                if ro.has_part {
                    nest += if ro.nparts > 0 { ro.nparts } else { 1 };
                }
            }
            let p_ptr = crate::scope::store::structs::CScopeParts::allocate(
                sift_pg_base::pg::held(fz.index),
                &mut *store,
                sift_pg_base::pg::held(fz.heap),
                &cfg,
                sift_pg_base::pg::held(fz.snap),
                (&raw mut pm).cast(),
                nest,
            )?;
            let mut bs = 0u32;
            for (r, ro) in sift_pg_base::guard::opt_slice(rout, nranges.max(0) as usize).iter().enumerate() {
                if !ro.has_part {
                    continue;
                }
                let np = if ro.nparts > 0 { ro.nparts } else { 1 };
                let ds = if np > 1 && ro.parts_dp != 0 {
                    sift_pg_dsa_get_addr(fz.dsa.cast(), ro.parts_dp).cast::<CSiftPartDesc>()
                } else {
                    &raw const ro.desc
                };
                let ds_s = sift_pg_base::guard::opt_slice(ds, np as usize);
                let rid = sift_pg_base::guard::opt_slice(ranges, r + 1)[r].id;
                for desc in ds_s {
                    let pt = sift_pg_part_open_desc(fz.index.as_ref(), &*core::ptr::from_ref(desc).cast(), rid as u32)?
                        .as_ptr();
                    let ng = (*(pt)).hdr().ngranules;
                    if ng == 0 {
                        continue;
                    }
                    (*p_ptr).add_slot(CScopeSlot::new(desc, rid, bs, ng, 0))?.part.set(pt);
                    bs += ng;
                }
            }
            crate::scope::store::pg::pg_try_copy(|| {
                *held_out = crate::scope::store::build_fused_rt::sift_f2s_fuse_holds(
                    &mut *fz_raw,
                    &mut *store.cast(),
                    s_idx,
                    p_ptr,
                    &mut pm,
                );
                crate::scope::store::rt::close_probe(&pm);
            })?;
            if *held_out {
                let p = &*p_ptr;
                if p.n.get() > 0 {
                    let n = p.n.get() as usize;
                    let slots = p.base_slots();
                    let mut entries: Vec<crate::f2::cube::abi::SiftScopePartMapEntryC> = Vec::with_capacity(n);
                    let mut pids: Vec<u64> = Vec::with_capacity(n);
                    for sl in slots {
                        entries.push(crate::f2::cube::abi::SiftScopePartMapEntryC {
                            part_gen: sl.part_gen,
                            base_granule_idx: sl.base,
                            ngranules: sl.ng,
                        });
                        pids.push(sl.part_id);
                    }
                    let use_pids = crate::scope::store::rt::parts_allow_part_align(
                        &entries[..(n as u32) as usize],
                        &pids[..(n as u32) as usize],
                        n as u32,
                    );
                    (*fs).spec.multi_part_ids = use_pids && crate::f2::cube::abi::part_ids_has_multi(&pids);
                    if (*pl_io).is_null() {
                        let _pl_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(plcx);
                        let arr = crate::scope::store::pg::pg_alloc_raw::<CSiftScopePartMapEntry>(n, false)?;
                        for (dst, sl) in sift_pg_base::guard::opt_slice_mut(arr, n).iter_mut().zip(slots) {
                            *dst = CSiftScopePartMapEntry {
                                part_gen: sl.part_gen,
                                base_granule_idx: sl.base,
                                ngranules: sl.ng,
                            };
                        }
                        *npl_io = n as u32;
                        *pl_io = arr;
                    }
                }
            }
            Ok(())
        })();
        drop(prev);
        let del_res = sift_pg_base::guard::call_host(|err| {
            crate::scope::store::pg::access::sift_f2s_pg_memory_context_delete(scx, err)
        });
        res.and(del_res)
    }
}
pub(crate) fn sift_pg_pck2_iter_diff_live(
    old: &SiftScopeMetaC,
    live: &SiftScopePairMapC,
    resumed: bool,
    start_member: i64,
    on_change: &mut dyn FnMut(i64) -> Result<(), sift_host::SiftError>,
    op_out: &mut u64,
    np_out: &mut u64,
    has_iter_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    *has_iter_out = false;
    let mut oi = if resumed {
        crate::f2::cube::pair_ckpt::pck2_iter_open(old.pair_ckpt_v2.get(), Some(start_member))?
    } else {
        crate::f2::cube::pair_ckpt::view::scope_member_iter_open(old)?
    };
    if oi.is_none() && old.hdr.nkeys != 0 {
        return Ok(());
    }
    let mut ni = crate::f2::cube::pair_ckpt::spm_iter_open(live, resumed.then_some(start_member))?;
    let (op, np) = crate::f2::cube::pair_ckpt::view::pair_iter_diff(oi.as_mut(), Some(&mut ni), on_change)?;
    *op_out = op;
    *np_out = np;
    *has_iter_out = true;
    Ok(())
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_pg_fileset_init_files(
    cx: &sift_abi::HostMemCtx,
    fs: &mut sift_abi::PgSharedFileSet,
    mem_out: &mut i32,
    keys_out: &mut i32,
    ords_out: &mut i32,
) -> Result<(), sift_host::SiftError> => {
        sift_pg_base::guard::call_host(|err| {
            crate::scope::store::pg::access::sift_f2s_pg_file_set_init(fs, cx.as_ptr(), 1, err)
        })?;
        let names = [c"members", c"keys", c"ordinals"];
        for (nm, out) in names.into_iter().zip([mem_out, keys_out, ords_out]) {
            let mut fa_i0: i64 = 0;
            sift_pg_base::guard::call_host(|err| {
                crate::scope::store::pg::access::sift_f2s_pg_file_set_create(
                    fs,
                    nm.as_ptr().cast(),
                    &raw mut fa_i0,
                    err,
                )
            })?;
            *out = fa_i0 as i32;
        }
        Ok(())
    };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_pg_fileset_open_files(
    fs: &mut sift_abi::PgSharedFileSet,
    mem_out: &mut i32,
    keys_out: &mut i32,
    ords_out: &mut i32,
) -> Result<(), sift_host::SiftError> => {
        let names = [c"members", c"keys", c"ordinals"];
        let mut any_bad = false;
        for (nm, out) in names.into_iter().zip([mem_out, keys_out, ords_out]) {
            let mut fa_i0: i64 = 0;
            sift_pg_base::guard::call_host(|err| {
                crate::scope::store::pg::access::sift_f2s_pg_file_set_open(
                    core::ptr::from_mut(fs).cast(),
                    nm.as_ptr().cast(),
                    &raw mut fa_i0,
                    err,
                )
            })?;
            let fd = fa_i0 as i32;
            *out = fd;
            if fd < 0 {
                any_bad = true;
            }
        }
        if any_bad {
            return sift_pg_base::guard::call_host(|err| {
                crate::scope::store::pg::access::sift_f2s_pg_error_fileset_open_files(
                    c"could not open scope pair pages".as_ptr().cast(),
                    err,
                )
            });
        }
        Ok(())
    };
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_file_rw(f: i32, buf: *mut u8, len: usize, off: i64, is_write: bool) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| crate::scope::store::pg::access::sift_f2s_pg_check_for_interrupts(i64::from(f), off, buf.cast(), len as u64, u64::from(is_write), err,));
}
