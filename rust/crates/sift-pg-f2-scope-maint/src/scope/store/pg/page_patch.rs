use super::storage;
use crate::c::sift_host_free;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePairMapC};
use crate::scope::store::abi::{CF2ScopeFuse, CFuseScope};
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::chunk::tree_types::{CScopeChunkReader, CScopeChunkTreeHdr};
use crate::scope::store::pairs_probe::CSiftScopePartMapEntry;
use crate::scope::store::pg::host_try_copy;
use crate::scope::store::pg::part_manifest::sift_pg_part_open_desc;
use crate::scope::store::pg::phase_stats::{
    sift_pg_dsa_get_addr, sift_pg_mcxt_switch, sift_pg_seg_corrupt,
};
use crate::scope::store::prebuilt_lineage::sift_rs_f2b_crc32c_shift_zeros;
use crate::scope::store::structs::CScopeSlot;
use crate::scope::store::types::CSiftPart;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftSecDirEntry;
use sift_abi::hash::crc32c_update;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
const PAGE_PAYLOAD_U64: u64 = sift_abi::format::SIFT_PAGE_PAYLOAD as u64;
use crate::f2::consts::SIFT_PT_PARTHDR;
const DATA_PAGE_TYPE: u64 = sift_pg_base::abi::consts_shared::SIFT_PT_DATA as u64;
use crate::f2::consts::{SEC_SCOPE_HDR, SIFT_SEC_FLAG_NO_CRC};
#[repr(C)]
struct PartHeaderData {
    magic: u32,
    version: u16,
    nsec: u16,
    crc32c: u32,
    flags: u32,
    part_gen: u64,
    part_id: u32,
    level: u16,
    ncols: u16,
    nrows: u64,
    stream_bytes: u64,
    ngranules: u32,
    granule_rows: u32,
    min_xid: u64,
    max_xid: u64,
    total_extents: u32,
    ninline_extents: u32,
    extlist_blk: u32,
    inline_meta_off: u32,
    inline_meta_len: u32,
    secdir_off: u32,
    extents_off: u32,
    fmt21_flags: u32,
}
const _: () = assert!(size_of::<PartHeaderData>() == 104);
#[repr(C)]
pub(crate) struct BuildRange {
    lo: [u8; 40],
    id: u64,
}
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
/* ---- Fast-Flip XLog Page Patching ---- */
unsafe fn open_patch_page(
    x: *mut sift_abi::handles::SiftXlog,
    x_n: &mut i32,
    rel: *mut HostRel,
    blk: u32,
    orig_out: &mut *mut c_void,
    wk_out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        for i in 0..*x_n {
            let mut qa_p1 = core::ptr::null_mut();
            let mut qa_p2 = core::ptr::null_mut();
            let mut qa_u1: u64 = 0;
            crate::try_status!(storage::sift_f2s_pg_buffer_get_block_number(
                i64::from(i),
                x.cast(),
                &raw mut qa_p1,
                &raw mut qa_p2,
                &raw mut qa_u1,
                err,
            ));
            if qa_u1 as u32 == blk {
                *wk_out = qa_p1.cast();
                *orig_out = qa_p2.cast();
                return SiftStatus::Ok;
            }
        }
        let mut ra_p2 = core::ptr::null_mut();
        let mut ra_p3 = core::ptr::null_mut();
        crate::try_status!(storage::sift_f2s_pg_xlog_register(
            x.cast(),
            rel.cast(),
            u64::from(blk),
            &raw mut ra_p2,
            &raw mut ra_p3,
            err,
        ));
        *x_n += 1;
        *wk_out = ra_p2.cast();
        *orig_out = ra_p3.cast();
        if crate::scope::store::pg::reads::sift_f2s_pg_test_dsm_fail(
            c"scope_flip".as_ptr().cast_mut().cast(),
        ) != 0
        {
            return crate::scope::store::pg::access::sift_f2s_pg_error_flip_page(err);
        }
        SiftStatus::Ok
    })
}
unsafe fn checked_patch_page(
    x: *mut sift_abi::handles::SiftXlog,
    x_n: &mut i32,
    rel: *mut HostRel,
    part: *const CSiftPart,
    blk: u32,
    ptype: u64,
    err: &mut SiftErrBuf,
) -> Result<(*mut c_void, *mut c_void), SiftStatus> {
    let mut orig = ptr::null_mut();
    let mut wk = ptr::null_mut();
    crate::check_status(unsafe {
        crate::status_of(err, open_patch_page(x, x_n, rel, blk, &mut orig, &mut wk))
    })?;
    let _ = unsafe {
        {
            crate::check_status(storage::sift_f2s_pg_page_expect(
                rel.cast(),
                orig.cast(),
                part.cast_mut().cast(),
                u64::from(blk),
                ptype,
                err,
            ))
            .map(|()| ())
        }
    }?;
    Ok((orig, wk))
}
unsafe fn patch_range(
    x: *mut sift_abi::handles::SiftXlog,
    x_n: &mut i32,
    rel: *mut HostRel,
    part: *const CSiftPart,
    soff: u64,
    data: *const u8,
    len: u64,
    zt: u64,
    delta_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let tot = len + zt;
        if tot == 0 {
            *delta_out = 0;
            return SiftStatus::Ok;
        }
        let mut off = soff;
        let mut done = 0u64;
        let mut oc = !0u32;
        let mut nc = !0u32;
        while done < tot {
            let ip = off % PAGE_PAYLOAD_U64;
            let tk = (tot - done).min(PAGE_PAYLOAD_U64 - ip);
            let page_idx = (off / PAGE_PAYLOAD_U64) as u32;
            let ba = match unsafe {
                {
                    let mut result_u2: u64 = 0;
                    crate::check_status(storage::sift_f2s_pg_part_page_block(
                        part.cast_mut().cast(),
                        u64::from(page_idx),
                        &raw mut result_u2,
                        err,
                    ))
                    .map(|()| result_u2)
                }
            } {
                Ok(a) => a,
                Err(st) => return st,
            };
            let blk = ba as u32;
            let (orig, wk) =
                match unsafe { checked_patch_page(x, x_n, rel, part, blk, DATA_PAGE_TYPE, err) } {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            let (go_p1, go_u1) = unsafe { page_get_data(orig.cast(), err) };
            let orig_data = go_p1.cast::<u8>();
            let used = go_u1;
            if ip + tk > used {
                let msg = format!(
                    "Block {blk}: in-place scope patch [{ip}, {}) exceeds used {used}.\0",
                    ip + tk
                );
                return unsafe {
                    crate::status_of(
                        err,
                        sift_pg_seg_corrupt(rel, (*part).hdr.part_gen, msg.as_ptr().cast()),
                    )
                };
            }
            let (gw_p1, _gw_u1) = unsafe { page_get_data(wk.cast(), err) };
            let dst = unsafe { gw_p1.cast::<u8>().add(ip as usize) };
            let orig_slice =
                unsafe { sift_pg_base::guard::opt_slice(orig_data.add(ip as usize), tk as usize) };
            oc = crc32c_update(oc, orig_slice);
            if done < len {
                let cp = tk.min(len - done);
                unsafe {
                    sift_pg_base::guard::copy_opt(data.add(done as usize), dst, cp as usize);
                    if cp < tk {
                        sift_pg_base::guard::opt_slice_mut(
                            dst.add(cp as usize),
                            (tk - cp) as usize,
                        )
                        .fill(0);
                    }
                }
            } else {
                unsafe { sift_pg_base::guard::opt_slice_mut(dst, tk as usize).fill(0) };
            }
            let new_slice = unsafe { sift_pg_base::guard::opt_slice(dst, tk as usize) };
            nc = crc32c_update(nc, new_slice);
            off += tk;
            done += tk;
        }
        *delta_out = (oc ^ !0u32) ^ (nc ^ !0u32);
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_pg_fast_flip_xlog_patch(
    rel: *mut HostRel,
    r_raw: &CScopeChunkReader,
    cth: *const CScopeChunkTreeHdr,
    nd: *const c_char,
    nl: u32,
    hsp: u64,
    inl: bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let r = r_raw;
        let pt = r.part;
        let sec = unsafe { &*r.sec.cast::<CSiftSecDirEntry>() };
        let x = unsafe { crate::f2::scope::store::common::host_alloc_cur(80, true, err) }
            .cast::<sift_abi::handles::SiftXlog>();
        if x.is_null() {
            return SiftStatus::ErrOom;
        }
        let ho = unsafe { sift_pg_base::pg::externs::InterruptHoldoffCount };
        let mut x_n = 0i32;
        let st = (|| -> SiftStatus {
            crate::try_status!(unsafe {
                storage::sift_f2s_pg_xlog_start(rel.cast(), x.cast(), err)
            });
            let mut cd = 0u32;
            if !inl {
                let mut d1 = 0u32;
                let mut d2 = 0u32;
                crate::try_status!(unsafe {
                    crate::status_of(
                        err,
                        patch_range(
                            x,
                            &mut x_n,
                            rel,
                            pt,
                            sec.off,
                            cth.cast::<u8>(),
                            size_of::<CScopeChunkTreeHdr>() as u64,
                            0,
                            &mut d1,
                        ),
                    )
                });
                crate::try_status!(unsafe {
                    crate::status_of(
                        err,
                        patch_range(
                            x,
                            &mut x_n,
                            rel,
                            pt,
                            sec.off + u64::from(r.hdr.hot_hdr_off),
                            nd.cast::<u8>(),
                            u64::from(nl),
                            hsp - u64::from(nl),
                            &mut d2,
                        ),
                    )
                });
                cd = sift_rs_f2b_crc32c_shift_zeros(
                    d1,
                    sec.len - size_of::<CScopeChunkTreeHdr>() as u64,
                ) ^ sift_rs_f2b_crc32c_shift_zeros(
                    d2,
                    sec.len - (u64::from(r.hdr.hot_hdr_off) + hsp),
                );
            }
            let (hblk, pgen) = unsafe { ((*pt).header_blk, (*pt).hdr.part_gen) };
            let (orig, hp) = match unsafe {
                checked_patch_page(x, &mut x_n, rel, pt, hblk, SIFT_PT_PARTHDR, err)
            } {
                Ok(v) => v,
                Err(st) => return st,
            };
            let mut suma_u1: u64 = 0;
            crate::try_status!(unsafe {
                storage::sift_f2s_pg_page_sum_ok(orig.cast(), &raw mut suma_u1, err)
            });
            if suma_u1 == 0 {
                let msg = format!("Block {hblk}: part header checksum mismatch.\0");
                return unsafe {
                    crate::status_of(err, sift_pg_seg_corrupt(rel, pgen, msg.as_ptr().cast()))
                };
            }
            let (ghp_p1, _ghp_u1) = unsafe { page_get_data(hp.cast(), err) };
            let hp_data = ghp_p1.cast::<u8>();
            let ph = unsafe { &*hp_data.cast::<PartHeaderData>() };
            let sdir = unsafe {
                hp_data
                    .add(ph.secdir_off as usize)
                    .cast::<CSiftSecDirEntry>()
            };
            let mut si = -1i32;
            for i in 0..ph.nsec as usize {
                if unsafe { (*sdir.add(i)).tag } == SEC_SCOPE_HDR {
                    si = i as i32;
                    break;
                }
            }
            if si < 0 {
                let msg = format!("Block {hblk}: missing scope section directory entry.\0");
                return unsafe {
                    crate::status_of(err, sift_pg_seg_corrupt(rel, pgen, msg.as_ptr().cast()))
                };
            }
            let s_ent = unsafe { &mut *sdir.add(si as usize) };
            if inl {
                let sb = unsafe { hp_data.add(s_ent.off as usize) };
                unsafe {
                    sift_pg_base::guard::copy_opt(
                        cth.cast::<u8>(),
                        sb,
                        size_of::<CScopeChunkTreeHdr>(),
                    );
                    sift_pg_base::guard::copy_opt(
                        nd.cast::<u8>(),
                        sb.add(r.hdr.hot_hdr_off as usize),
                        nl as usize,
                    );
                    if hsp > u64::from(nl) {
                        sift_pg_base::guard::opt_slice_mut(
                            sb.add((u64::from(r.hdr.hot_hdr_off) + u64::from(nl)) as usize),
                            (hsp - u64::from(nl)) as usize,
                        )
                        .fill(0);
                    }
                    if (s_ent.flags & SIFT_SEC_FLAG_NO_CRC) == 0 {
                        let slice = sift_pg_base::guard::opt_slice(sb, s_ent.len as usize);
                        s_ent.crc32c = sift_abi::hash::crc32c(slice);
                    }
                }
            } else if (s_ent.flags & SIFT_SEC_FLAG_NO_CRC) == 0 {
                s_ent.crc32c ^= cd;
            }
            crate::try_status!(unsafe { storage::sift_f2s_pg_page_seal(hp.cast(), err) });
            unsafe { storage::sift_f2s_pg_xlog_done(x.cast(), err) }
        })();
        if st != SiftStatus::Ok {
            let mut ign = SiftErrBuf::default();
            let _ = unsafe {
                storage::sift_f2s_pg_xlog_catch_release(x.cast(), u64::from(ho), &mut ign)
            };
        }
        unsafe { sift_host_free(x) };
        st
    })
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
    sift_pg_base::guard::call_host(|err| unsafe {
        *held_out = false;
        let fz = &*fz_raw;
        let h = fz.h;
        let fs = h.add(1).cast::<CFuseScope>().add(s_idx as usize);
        let plcx = crate::scope::store::pg::pg_cur_mcxt();
        let (scx, prev) = match crate::scope::store::pg::pg_mcxt_enter(
            plcx,
            c"sift scope fused par check".as_ptr(),
            err,
        ) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut cfg = CScopeCfgFull::default();
        let mut pm = SiftScopePairMapC::default();
        let st2 = crate::status_of(
            err,
            crate::scope::store::pg::bridge::sift_pg_fuse_pm_view(h.cast(), fs, &mut pm),
        );
        if st2 != SiftStatus::Ok {
            let _ = sift_pg_mcxt_switch(prev);
            let _ = crate::scope::store::pg::access::sift_f2s_pg_memory_context_delete(scx, err);
            return st2;
        }
        let st3 = host_try_copy(err, || {
            crate::scope::store::build_fused_rt::sift_f2s_fuse_cfg(
                fz.index,
                store.cast(),
                fs,
                &(*fs).maps,
                &mut cfg,
            );
        });
        if st3 != SiftStatus::Ok {
            let _ = sift_pg_mcxt_switch(prev);
            let _ = crate::scope::store::pg::access::sift_f2s_pg_memory_context_delete(scx, err);
            return st3;
        }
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
        let st4 = crate::status_of(
            err,
            crate::scope::store::pg::bridge::sift_pg_scan_parts_new(
                fz.index,
                store,
                fz.heap,
                (&raw const cfg).cast(),
                fz.snap,
                (&raw mut pm).cast(),
                nest,
                &mut p_ptr,
            ),
        );
        if st4 != SiftStatus::Ok {
            let _ = sift_pg_mcxt_switch(prev);
            let _ = crate::scope::store::pg::access::sift_f2s_pg_memory_context_delete(scx, err);
            return st4;
        }
        let mut bs = 0u32;
        let mut st_loop = SiftStatus::Ok;
        for (r, ro) in sift_pg_base::guard::opt_slice(rout, nranges.max(0) as usize)
            .iter()
            .enumerate()
        {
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
                st_loop = crate::status_of(
                    err,
                    sift_pg_part_open_desc(fz.index, ds.add(k).cast(), rid as u32, &mut pt),
                );
                if st_loop != SiftStatus::Ok {
                    break;
                }
                let ng = (*(pt)).hdr.ngranules;
                if ng == 0 {
                    continue;
                }
                let mut sl = ptr::null_mut();
                st_loop = crate::status_of(
                    err,
                    crate::scope::store::pg::bridge::sift_pg_scan_parts_add(
                        p_ptr,
                        ds.add(k),
                        rid,
                        bs,
                        ng,
                        &mut sl,
                    ),
                );
                if st_loop != SiftStatus::Ok {
                    break;
                }
                (*(sl.cast::<CScopeSlot>())).part = pt;
                bs += ng;
            }
            if st_loop != SiftStatus::Ok {
                break;
            }
        }
        if st_loop == SiftStatus::Ok {
            st_loop = host_try_copy(err, || {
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
            });
        }
        if st_loop == SiftStatus::Ok && *held_out {
            let p = &*p_ptr;
            if p.n > 0 {
                let n = p.n as usize;
                let slots = sift_pg_base::guard::opt_slice(p.s, n);
                let mut entries: Vec<crate::f2::cube::abi::SiftScopePartMapEntryC> =
                    Vec::with_capacity(n);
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
                    entries.as_ptr(),
                    pids.as_ptr(),
                    n as u32,
                );
                (*fs).spec.multi_part_ids =
                    use_pids && crate::f2::cube::abi::part_ids_has_multi(&pids);
                if (*pl_io).is_null() {
                    let _ = sift_pg_mcxt_switch(plcx);
                    match crate::scope::store::pg::pg_alloc_raw::<CSiftScopePartMapEntry>(
                        n, false, err,
                    ) {
                        Err(st) => st_loop = st,
                        Ok(arr) => {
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
            }
        }
        let _ = sift_pg_mcxt_switch(prev);
        let _ = crate::scope::store::pg::access::sift_f2s_pg_memory_context_delete(scx, err);
        st_loop
    })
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
    sift_pg_base::guard::call_host(|err| unsafe {
        *has_iter_out = false;
        let mut oi: *mut c_void = ptr::null_mut();
        crate::try_status!(host_try_copy(err, || {
            let m = &*old;
            oi = if resumed {
                crate::f2::cube::api::sift_pck2_iter_open_from(&m.pair_ckpt_v2, start_member).cast()
            } else {
                crate::f2::cube::api_build::sift_scope_member_iter_open(m).cast()
            };
        }));
        let nkeys = (*(old)).hdr.nkeys;
        if oi.is_null() && nkeys != 0 {
            return SiftStatus::Ok;
        }
        let mut ni: *mut c_void = ptr::null_mut();
        let st2 = host_try_copy(err, || {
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
                let _ = storage::sift_f2s_pg_pair_iter_close(it.cast(), err);
            }
        }
        if st2 == SiftStatus::Ok {
            *has_iter_out = true;
        }
        st2
    })
}
pub(crate) unsafe fn sift_pg_fileset_init_files(
    cx: *mut sift_abi::HostMemCtx,
    fs: *mut sift_abi::PgSharedFileSet,
    cb: *mut c_void,
    mem_out: *mut i32,
    keys_out: *mut i32,
    ords_out: *mut i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        crate::try_status!(unsafe {
            crate::scope::store::pg::access::sift_f2s_pg_palloc_object(fs, cb.cast(), cx, 1, err)
        });
        let names = [c"members".as_ptr(), c"keys".as_ptr(), c"ordinals".as_ptr()];
        let outs = [mem_out, keys_out, ords_out];
        for (nm, out) in names.into_iter().zip(outs) {
            unsafe {
                let mut fa_i0: i64 = 0;
                crate::try_status!(
                    crate::scope::store::pg::access::sift_f2s_pg_file_set_create(
                        fs,
                        nm.cast_mut().cast(),
                        &raw mut fa_i0,
                        err,
                    )
                );
                *out = fa_i0 as i32;
            }
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_pg_fileset_open_files(
    fs: *mut c_void,
    mem_out: *mut i32,
    keys_out: *mut i32,
    ords_out: *mut i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let names = [c"members".as_ptr(), c"keys".as_ptr(), c"ordinals".as_ptr()];
        let outs = [mem_out, keys_out, ords_out];
        let mut any_bad = false;
        for (nm, out) in names.into_iter().zip(outs) {
            let mut fa_i0: i64 = 0;
            crate::try_status!(crate::scope::store::pg::access::sift_f2s_pg_file_set_open(
                fs.cast(),
                nm.cast_mut().cast(),
                &raw mut fa_i0,
                err,
            ));
            let fd = fa_i0 as i32;
            *out = fd;
            if fd < 0 {
                any_bad = true;
            }
        }
        if any_bad {
            return crate::scope::store::pg::access::sift_f2s_pg_error_fileset_open_files(
                ((c"could not open scope pair pages".as_ptr().cast() as *const u8).cast_mut())
                    .cast(),
                err,
            );
        }
        SiftStatus::Ok
    })
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_file_rw(f: i32, buf: *mut u8, len: usize, off: i64, is_write: bool) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { crate::scope::store::pg::access::sift_f2s_pg_check_for_interrupts(i64::from(f), off, buf.cast(), len as u64, u64::from(is_write), err,) });
}
#[inline]
unsafe fn page_get_data(page: *mut core::ffi::c_char, err: *mut SiftErrBuf) -> (*mut u8, u64) {
    unsafe {
        let mut p = core::ptr::null_mut();
        let mut u = 0u64;
        let _ = storage::sift_f2s_pg_page_get_data(page, &raw mut p, &raw mut u, err);
        (p.cast(), u)
    }
}
