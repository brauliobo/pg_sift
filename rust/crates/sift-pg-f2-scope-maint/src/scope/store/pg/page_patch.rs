use super::storage;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePairMapC};
use crate::scope::store::abi::{CF2ScopeFuse, CFuseScope};
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::pairs_probe::CSiftScopePartMapEntry;
use crate::scope::store::pg::part_manifest::sift_pg_part_open_desc;
use crate::scope::store::pg::phase_stats::sift_pg_dsa_get_addr;
use crate::scope::store::structs::CScopeSlot;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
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
    #[cfg_attr(not(feature = "testing"), allow(dead_code))] pub(crate) sift_pg_fast_flip_verify_crc(rel: *mut HostRel, blk: u32, part_gen: u64, expect_len: u64) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { storage::sift_f2s_pg_mem_allocset_create(rel.cast(), u64::from(blk), part_gen, expect_len, err,) });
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
        let (scx, prev) = crate::scope::store::pg::pg_mcxt_enter(plcx, c"sift scope fused par check".as_ptr())?;
        let res: Result<(), sift_host::SiftError> = (|| {
            let mut cfg = CScopeCfgFull::default();
            let mut pm = SiftScopePairMapC::default();
            crate::scope::store::pg::bridge::sift_pg_fuse_pm_view(h.cast(), fs, &mut pm)?;
            crate::scope::store::pg::pg_try_copy(|| {
                crate::scope::store::build_fused_rt::sift_f2s_fuse_cfg(
                    fz.index,
                    store.cast(),
                    fs,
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
            let mut p_ptr = ptr::null_mut();
            crate::scope::store::pg::bridge::sift_pg_scan_parts_new(
                fz.index,
                store,
                fz.heap,
                (&raw const cfg).cast(),
                fz.snap,
                (&raw mut pm).cast(),
                nest,
                &mut p_ptr,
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
                let rid = (*ranges.add(r)).id;
                for k in 0..np as usize {
                    let mut pt = ptr::null_mut();
                    sift_pg_part_open_desc(fz.index, ds.add(k).cast(), rid as u32, &mut pt)?;
                    let ng = (*(pt)).hdr().ngranules;
                    if ng == 0 {
                        continue;
                    }
                    let mut sl = ptr::null_mut();
                    crate::scope::store::pg::bridge::sift_pg_scan_parts_add(&*p_ptr, ds.add(k), rid, bs, ng, &mut sl)?;
                    (*(sl.cast::<CScopeSlot>())).part = pt;
                    bs += ng;
                }
            }
            crate::scope::store::pg::pg_try_copy(|| {
                *held_out = crate::scope::store::build_fused_rt::sift_f2s_fuse_holds(
                    fz_raw,
                    store.cast(),
                    s_idx,
                    p_ptr,
                    &mut pm,
                );
                if !pm.probe.is_null() {
                    #[repr(C)]
                    struct ProbeHdr {
                        arg: *mut c_void,
                        #[cfg(feature = "testing")]
                        _lookups: u64,
                        #[cfg(feature = "testing")]
                        _quiet: u64,
                        _lb: *const c_void,
                        _ma: *const c_void,
                        _ka: *const c_void,
                        _oa: *const c_void,
                        close: Option<unsafe extern "C" fn(*mut c_void)>,
                    }
                    let pr = &*pm.probe.cast::<ProbeHdr>();
                    if let Some(close_fn) = pr.close {
                        close_fn(pr.arg);
                    }
                }
            })?;
            if *held_out {
                let p = &*p_ptr;
                if p.n.get() > 0 {
                    let n = p.n.get() as usize;
                    let slots = sift_pg_base::guard::opt_slice(p.s, n);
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
                    let use_pids =
                        crate::scope::store::rt::parts_allow_part_align(entries.as_ptr(), pids.as_ptr(), n as u32);
                    (*fs).spec.multi_part_ids = use_pids && crate::f2::cube::abi::part_ids_has_multi(&pids);
                    if (*pl_io).is_null() {
                        let _pl_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(plcx);
                        let arr = crate::scope::store::pg::pg_alloc_raw::<CSiftScopePartMapEntry>(n, false)?;
                        for (i, sl) in slots.iter().enumerate() {
                            *arr.add(i) = CSiftScopePartMapEntry {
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
        let _ = sift_pg_base::guard::call_host(|err| {
            crate::scope::store::pg::access::sift_f2s_pg_memory_context_delete(scx, err)
        });
        res
    }
}
pub(crate) unsafe fn sift_pg_pck2_iter_diff_live(
    old: *const SiftScopeMetaC,
    live: *const SiftScopePairMapC,
    resumed: bool,
    start_member: i64,
    cb: unsafe extern "C" fn(*mut c_void, i64, i64, u64, u64),
    arg: *mut c_void,
    op_out: &mut u64,
    np_out: &mut u64,
    has_iter_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *has_iter_out = false;
        let mut oi: *mut c_void = ptr::null_mut();
        crate::scope::store::pg::pg_try_copy(|| {
            let m = &*old;
            oi = if resumed {
                crate::f2::cube::api::sift_pck2_iter_open_from(&m.pair_ckpt_v2, start_member).cast()
            } else {
                crate::f2::cube::api_build::sift_scope_member_iter_open(m).cast()
            };
        })?;
        let nkeys = (*(old)).hdr.nkeys;
        if oi.is_null() && nkeys != 0 {
            return Ok(());
        }
        let mut ni: *mut c_void = ptr::null_mut();
        let res = crate::scope::store::pg::pg_try_copy(|| {
            ni = if resumed {
                crate::f2::cube::api_io::sift_spm_iter_open_from(live, start_member).cast()
            } else {
                crate::f2::cube::api_io::sift_spm_iter_open(live).cast()
            };
            crate::f2::cube::api::sift_pair_iter_diff(
                oi.cast(),
                ni.cast(),
                core::ptr::with_exposed_provenance(cb as usize),
                arg,
                op_out,
                np_out,
            );
        });
        for it in [oi, ni] {
            if !it.is_null() {
                let _ = sift_pg_base::guard::call_host(|err| storage::sift_f2s_pg_pair_iter_close(it.cast(), err));
            }
        }
        res?;
        *has_iter_out = true;
        Ok(())
    }
}
pub(crate) unsafe fn sift_pg_fileset_init_files(
    cx: *mut sift_abi::HostMemCtx,
    fs: *mut sift_abi::PgSharedFileSet,
    mem_out: *mut i32,
    keys_out: *mut i32,
    ords_out: *mut i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::access::sift_f2s_pg_file_set_init(fs, cx, 1, err)
    })?;
    let names = [c"members".as_ptr(), c"keys".as_ptr(), c"ordinals".as_ptr()];
    let outs = [mem_out, keys_out, ords_out];
    for (nm, out) in names.into_iter().zip(outs) {
        let mut fa_i0: i64 = 0;
        sift_pg_base::guard::call_host(|err| unsafe {
            crate::scope::store::pg::access::sift_f2s_pg_file_set_create(fs, nm.cast(), &raw mut fa_i0, err)
        })?;
        unsafe { *out = fa_i0 as i32 };
    }
    Ok(())
}
pub(crate) unsafe fn sift_pg_fileset_open_files(
    fs: *mut c_void,
    mem_out: *mut i32,
    keys_out: *mut i32,
    ords_out: *mut i32,
) -> Result<(), sift_host::SiftError> {
    let names = [c"members".as_ptr(), c"keys".as_ptr(), c"ordinals".as_ptr()];
    let outs = [mem_out, keys_out, ords_out];
    let mut any_bad = false;
    for (nm, out) in names.into_iter().zip(outs) {
        let mut fa_i0: i64 = 0;
        sift_pg_base::guard::call_host(|err| unsafe {
            crate::scope::store::pg::access::sift_f2s_pg_file_set_open(fs.cast(), nm.cast(), &raw mut fa_i0, err)
        })?;
        let fd = fa_i0 as i32;
        unsafe { *out = fd };
        if fd < 0 {
            any_bad = true;
        }
    }
    if any_bad {
        return sift_pg_base::guard::call_host(|err| unsafe {
            crate::scope::store::pg::access::sift_f2s_pg_error_fileset_open_files(
                ((c"could not open scope pair pages".as_ptr().cast() as *const u8).cast_mut()).cast(),
                err,
            )
        });
    }
    Ok(())
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_file_rw(f: i32, buf: *mut u8, len: usize, off: i64, is_write: bool) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { crate::scope::store::pg::access::sift_f2s_pg_check_for_interrupts(i64::from(f), off, buf.cast(), len as u64, u64::from(is_write), err,) });
}
