//! Rust orchestration replacing fast-flip WAL page patching, fused scope check,
//! pck2 diff iterator, and pair-pages FileSet I/O from `f2_scope_pg_v3_leaf.c`.

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CSiftSecDirEntry;
use sift_abi::hash::crc32c_update;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_free;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopePairMapC};
use sift_pg_base::abi::sift_types::CSiftPartDesc;

use super::super::cfg_structs::CScopeCfgFull;
use super::super::chunk_tree_types::{CScopeChunkReader, CScopeChunkTreeHdr};
use super::super::pairs_probe::CSiftScopePartMapEntry;
use super::super::prebuilt_lineage::sift_rs_f2b_crc32c_shift_zeros;
use super::super::store_abi::{CF2ScopeFuse, CFuseScope};
use super::super::store_structs::CSiftPart;
use super::super::structs::{CScopeParts, CScopeSlot};
use super::part_manifest::sift_pg_part_open_desc;
use super::phase_stats::{sift_pg_dsa_get_addr, sift_pg_mcxt_switch, sift_pg_seg_corrupt};
use super::{F2ScopeArgs, host_try_copy, pg_a, pg_b, pg_err_a, pg_q, pg_q0};

const PAGE_PAYLOAD_U64: u64 = sift_abi::format::SIFT_PAGE_PAYLOAD as u64;

use crate::f2::consts::SIFT_PT_PARTHDR;
const DATA_PAGE_TYPE: u64 = sift_pg_base::abi::consts_shared::SIFT_PT_DATA as u64;
use crate::f2::consts::SEC_SCOPE_HDR;

use crate::f2::consts::SIFT_SEC_FLAG_NO_CRC;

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
struct BuildRange {
    lo: [u8; 40],
    id: u64,
}
const _: () = assert!(size_of::<BuildRange>() == 48);

#[repr(C)]
struct BuildRangeOut {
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

unsafe fn flip_page(
    x: *mut c_void,
    x_n: &mut i32,
    rel: *mut c_void,
    blk: u32,
    orig_out: &mut *mut c_void,
    wk_out: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    for i in 0..*x_n {
        let mut qa = F2ScopeArgs::default();
        qa.u[0] = 9;
        qa.p[0] = x;
        qa.i[0] = i64::from(i);
        let st = unsafe { pg_b(40, &mut qa, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        if qa.u[1] as u32 == blk {
            *wk_out = qa.p[1];
            *orig_out = qa.p[2];
            return SiftStatus::Ok;
        }
    }
    let mut ra = F2ScopeArgs::default();
    ra.u[0] = 1;
    ra.p[0] = x;
    ra.p[1] = rel;
    ra.u[1] = u64::from(blk);
    let st = unsafe { pg_b(40, &mut ra, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    *x_n += 1;
    *wk_out = ra.p[2];
    *orig_out = ra.p[3];
    let mut fa = F2ScopeArgs::default();
    fa.u[0] = 19;
    fa.p[0] = c"scope_flip".as_ptr().cast_mut().cast();
    if unsafe { pg_q(1, &mut fa) != 0 } {
        return unsafe { pg_err_a(15, ptr::null(), ptr::null(), 0, 0, 0, err) };
    }
    SiftStatus::Ok
}

unsafe fn flip_expect_page(
    x: *mut c_void,
    x_n: &mut i32,
    rel: *mut c_void,
    part: *const CSiftPart,
    blk: u32,
    ptype: u64,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, *mut c_void), SiftStatus> {
    let mut orig: *mut c_void = ptr::null_mut();
    let mut wk: *mut c_void = ptr::null_mut();
    let st = unsafe { flip_page(x, x_n, rel, blk, &mut orig, &mut wk, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let _ = unsafe {
        super::pg_b_call(
            40,
            2,
            &[rel, orig, part.cast_mut().cast()],
            &[u64::from(blk), ptype],
            &[],
            err,
        )
    }?;
    Ok((orig, wk))
}

unsafe fn flip_patch_rng(
    x: *mut c_void,
    x_n: &mut i32,
    rel: *mut c_void,
    part: *const CSiftPart,
    soff: u64,
    data: *const u8,
    len: u64,
    zt: u64,
    delta_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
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
            super::pg_b_call(
                40,
                7,
                &[part.cast_mut().cast()],
                &[u64::from(page_idx)],
                &[],
                err,
            )
        } {
            Ok(a) => a,
            Err(st) => return st,
        };
        let blk = ba.u[2] as u32;
        let (orig, wk) =
            match unsafe { flip_expect_page(x, x_n, rel, part, blk, DATA_PAGE_TYPE, err) } {
                Ok(v) => v,
                Err(st) => return st,
            };
        let mut go = F2ScopeArgs::default();
        go.u[0] = 8;
        go.p[0] = orig;
        let _ = unsafe { pg_b(40, &mut go, err) };
        let orig_data = go.p[1].cast::<u8>();
        let used = go.u[1];
        if ip + tk > used {
            let msg = format!(
                "Block {blk}: in-place scope patch [{ip}, {}) exceeds used {used}.\0",
                ip + tk
            );
            return unsafe {
                sift_pg_seg_corrupt(rel, (*part).hdr.part_gen, msg.as_ptr().cast(), err)
            };
        }
        let mut gw = F2ScopeArgs::default();
        gw.u[0] = 8;
        gw.p[0] = wk;
        let _ = unsafe { pg_b(40, &mut gw, err) };
        let dst = unsafe { gw.p[1].cast::<u8>().add(ip as usize) };
        let orig_slice =
            unsafe { core::slice::from_raw_parts(orig_data.add(ip as usize), tk as usize) };
        oc = crc32c_update(oc, orig_slice);
        if done < len {
            let cp = tk.min(len - done);
            unsafe {
                ptr::copy_nonoverlapping(data.add(done as usize), dst, cp as usize);
                if cp < tk {
                    ptr::write_bytes(dst.add(cp as usize), 0, (tk - cp) as usize);
                }
            }
        } else {
            unsafe { ptr::write_bytes(dst, 0, tk as usize) };
        }
        let new_slice = unsafe { core::slice::from_raw_parts(dst, tk as usize) };
        nc = crc32c_update(nc, new_slice);
        off += tk;
        done += tk;
    }
    *delta_out = (oc ^ !0u32) ^ (nc ^ !0u32);
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_fast_flip_xlog_patch(
    rel: *mut c_void,
    r_raw: *const c_void,
    cth: *const CScopeChunkTreeHdr,
    nd: *const c_char,
    nl: u32,
    hsp: u64,
    inl: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let r = unsafe { &*r_raw.cast::<CScopeChunkReader>() };
    let pt = r.part.cast::<CSiftPart>();
    let sec = unsafe { &*r.sec.cast::<CSiftSecDirEntry>() };
    let x = unsafe { crate::f2::scope::store::common::host_alloc_cur(80, true, err) };
    if x.is_null() {
        return SiftStatus::ErrOom;
    }
    let ho = unsafe { pg_q0(1, 17) as u32 };
    let mut x_n = 0i32;
    let st = (|| -> SiftStatus {
        let mut sa = F2ScopeArgs::default();
        sa.p[0] = rel;
        sa.p[1] = x;
        let st0 = unsafe { pg_b(40, &mut sa, err) };
        if st0 != SiftStatus::Ok {
            return st0;
        }
        let mut cd = 0u32;
        if !inl {
            let mut d1 = 0u32;
            let mut d2 = 0u32;
            let st1 = unsafe {
                flip_patch_rng(
                    x,
                    &mut x_n,
                    rel,
                    pt,
                    sec.off,
                    cth.cast::<u8>(),
                    size_of::<CScopeChunkTreeHdr>() as u64,
                    0,
                    &mut d1,
                    err,
                )
            };
            if st1 != SiftStatus::Ok {
                return st1;
            }
            let st2 = unsafe {
                flip_patch_rng(
                    x,
                    &mut x_n,
                    rel,
                    pt,
                    sec.off + u64::from(r.hdr.hot_hdr_off),
                    nd.cast::<u8>(),
                    u64::from(nl),
                    hsp - u64::from(nl),
                    &mut d2,
                    err,
                )
            };
            if st2 != SiftStatus::Ok {
                return st2;
            }
            cd = sift_rs_f2b_crc32c_shift_zeros(
                d1,
                sec.len - size_of::<CScopeChunkTreeHdr>() as u64,
            ) ^ sift_rs_f2b_crc32c_shift_zeros(
                d2,
                sec.len - (u64::from(r.hdr.hot_hdr_off) + hsp),
            );
        }
        let hblk = unsafe { (*pt).header_blk };
        let pgen = unsafe { (*pt).hdr.part_gen };
        let (orig, hp) =
            match unsafe { flip_expect_page(x, &mut x_n, rel, pt, hblk, SIFT_PT_PARTHDR, err) } {
                Ok(v) => v,
                Err(st) => return st,
            };
        let mut suma = F2ScopeArgs::default();
        suma.u[0] = 3;
        suma.p[0] = orig;
        let st5 = unsafe { pg_b(40, &mut suma, err) };
        if st5 != SiftStatus::Ok {
            return st5;
        }
        if suma.u[1] == 0 {
            let msg = format!("Block {hblk}: part header checksum mismatch.\0");
            return unsafe { sift_pg_seg_corrupt(rel, pgen, msg.as_ptr().cast(), err) };
        }
        let mut ghp = F2ScopeArgs::default();
        ghp.u[0] = 8;
        ghp.p[0] = hp;
        let _ = unsafe { pg_b(40, &mut ghp, err) };
        let hp_data = ghp.p[1].cast::<u8>();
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
            return unsafe { sift_pg_seg_corrupt(rel, pgen, msg.as_ptr().cast(), err) };
        }
        let s_ent = unsafe { &mut *sdir.add(si as usize) };
        if inl {
            let sb = unsafe { hp_data.add(s_ent.off as usize) };
            unsafe {
                ptr::copy_nonoverlapping(cth.cast::<u8>(), sb, size_of::<CScopeChunkTreeHdr>());
                ptr::copy_nonoverlapping(
                    nd.cast::<u8>(),
                    sb.add(r.hdr.hot_hdr_off as usize),
                    nl as usize,
                );
                if hsp > u64::from(nl) {
                    ptr::write_bytes(
                        sb.add((u64::from(r.hdr.hot_hdr_off) + u64::from(nl)) as usize),
                        0,
                        (hsp - u64::from(nl)) as usize,
                    );
                }
                if (s_ent.flags & SIFT_SEC_FLAG_NO_CRC) == 0 {
                    let slice = core::slice::from_raw_parts(sb, s_ent.len as usize);
                    s_ent.crc32c = sift_abi::hash::crc32c(slice);
                }
            }
        } else if (s_ent.flags & SIFT_SEC_FLAG_NO_CRC) == 0 {
            s_ent.crc32c ^= cd;
        }
        let mut sla = F2ScopeArgs::default();
        sla.u[0] = 4;
        sla.p[0] = hp;
        let st6 = unsafe { pg_b(40, &mut sla, err) };
        if st6 != SiftStatus::Ok {
            return st6;
        }
        let mut da = F2ScopeArgs::default();
        da.u[0] = 5;
        da.p[0] = x;
        unsafe { pg_b(40, &mut da, err) }
    })();
    if st != SiftStatus::Ok {
        let mut ca = F2ScopeArgs::default();
        ca.u[0] = 6;
        ca.p[0] = x;
        ca.u[1] = u64::from(ho);
        let mut ign = SiftErrBuf::zeroed();
        let _ = unsafe { pg_b(40, &mut ca, &mut ign) };
    }
    unsafe { sift_host_free(x) };
    st
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_pg_fast_flip_verify_crc(
    rel: *mut c_void,
    blk: u32,
    part_gen: u64,
    expect_len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 10;
    a.p[0] = rel;
    a.u[1] = u64::from(blk);
    a.u[2] = part_gen;
    a.u[3] = expect_len;
    unsafe { pg_b(40, &mut a, err) }
}

/* ---- Fused Scope Check / Pck2 Diff / Pair-Pages FileSet ---- */

pub(crate) unsafe fn sift_pg_fuse_scope_check(
    fz_raw: *mut c_void,
    store: *mut c_void,
    s_idx: i32,
    ranges_raw: *const c_void,
    rout_raw: *const c_void,
    nranges: i32,
    conc: bool,
    held_out: *mut bool,
    pl_io: *mut *mut CSiftScopePartMapEntry,
    npl_io: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *held_out = false };
    let fz = unsafe { &*fz_raw.cast::<CF2ScopeFuse>() };
    let h = fz.h;
    let fs = unsafe { h.add(1).cast::<CFuseScope>().add(s_idx as usize) };
    let plcx = unsafe { super::pg_cur_mcxt() };
    let (scx, prev) =
        match unsafe { super::pg_mcxt_enter(plcx, c"sift scope fused par check".as_ptr(), err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
    let mut cfg: CScopeCfgFull = unsafe { core::mem::zeroed() };
    let mut pm: SiftScopePairMapC = unsafe { core::mem::zeroed() };
    let st2 = unsafe { super::bridge_ops::sift_pg_fuse_pm_view(h.cast(), fs.cast(), &mut pm, err) };
    if st2 != SiftStatus::Ok {
        let _ = unsafe { sift_pg_mcxt_switch(prev) };
        let mut da = F2ScopeArgs::default();
        da.u[0] = 5;
        da.p[0] = scx;
        let _ = unsafe { pg_a(10, &mut da, err) };
        return st2;
    }
    let st3 = unsafe {
        host_try_copy(
            || {
                super::super::build_fused_rt::sift_f2s_fuse_cfg(
                    fz.index,
                    store.cast(),
                    fs,
                    &(*fs).maps,
                    &mut cfg,
                );
            },
            err,
        )
    };
    if st3 != SiftStatus::Ok {
        let _ = unsafe { sift_pg_mcxt_switch(prev) };
        let mut da = F2ScopeArgs::default();
        da.u[0] = 5;
        da.p[0] = scx;
        let _ = unsafe { pg_a(10, &mut da, err) };
        return st3;
    }
    pm.from_btree &= !conc;
    let ranges = ranges_raw.cast::<BuildRange>();
    let rout = rout_raw.cast::<BuildRangeOut>();
    let mut nest = 0i32;
    for r in 0..nranges.max(0) as usize {
        let ro = unsafe { &*rout.add(r) };
        if ro.has_part {
            nest += if ro.nparts > 0 { ro.nparts } else { 1 };
        }
    }
    let mut p_ptr: *mut c_void = ptr::null_mut();
    let st4 = unsafe {
        super::bridge_ops::sift_pg_scan_parts_new(
            fz.index,
            store,
            fz.heap,
            (&raw const cfg).cast(),
            fz.snap,
            (&raw mut pm).cast(),
            nest,
            &mut p_ptr,
            err,
        )
    };
    if st4 != SiftStatus::Ok {
        let _ = unsafe { sift_pg_mcxt_switch(prev) };
        let mut da = F2ScopeArgs::default();
        da.u[0] = 5;
        da.p[0] = scx;
        let _ = unsafe { pg_a(10, &mut da, err) };
        return st4;
    }
    let mut bs = 0u32;
    let mut st_loop = SiftStatus::Ok;
    for r in 0..nranges.max(0) as usize {
        let ro = unsafe { &*rout.add(r) };
        if !ro.has_part {
            continue;
        }
        let np = if ro.nparts > 0 { ro.nparts } else { 1 };
        let ds = if np > 1 && ro.parts_dp != 0 {
            unsafe { sift_pg_dsa_get_addr(fz.dsa, ro.parts_dp).cast::<CSiftPartDesc>() }
        } else {
            &raw const ro.desc
        };
        let rid = unsafe { (*ranges.add(r)).id };
        for k in 0..np as usize {
            let mut pt: *mut c_void = ptr::null_mut();
            st_loop = unsafe {
                sift_pg_part_open_desc(fz.index, ds.add(k).cast(), rid as u32, &mut pt, err)
            };
            if st_loop != SiftStatus::Ok {
                break;
            }
            let ng = unsafe { (*(pt.cast::<CSiftPart>())).hdr.ngranules };
            if ng == 0 {
                continue;
            }
            let mut sl: *mut c_void = ptr::null_mut();
            st_loop = unsafe {
                super::bridge_ops::sift_pg_scan_parts_add(
                    p_ptr,
                    ds.add(k),
                    rid,
                    bs,
                    ng,
                    &mut sl,
                    err,
                )
            };
            if st_loop != SiftStatus::Ok {
                break;
            }
            unsafe { (*(sl.cast::<CScopeSlot>())).part = pt };
            bs += ng;
        }
        if st_loop != SiftStatus::Ok {
            break;
        }
    }
    if st_loop == SiftStatus::Ok {
        st_loop = unsafe {
            host_try_copy(
                || {
                    *held_out = super::super::build_fused_rt::sift_f2s_fuse_holds(
                        fz_raw.cast(),
                        store.cast(),
                        s_idx,
                        p_ptr.cast(),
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
                },
                err,
            )
        };
    }
    if st_loop == SiftStatus::Ok && unsafe { *held_out && (*pl_io).is_null() } {
        let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
        if p.n > 0 {
            let _ = unsafe { sift_pg_mcxt_switch(plcx) };
            let n = p.n as usize;
            match unsafe { super::pg_alloc_raw::<CSiftScopePartMapEntry>(n, false, err) } {
                Err(st) => st_loop = st,
                Ok(arr) => {
                    for i in 0..n {
                        let sl = unsafe { &*p.s.add(i) };
                        unsafe {
                            *arr.add(i) = CSiftScopePartMapEntry {
                                part_gen: sl.part_gen,
                                base_granule_idx: sl.base,
                                ngranules: sl.ng,
                            };
                        }
                    }
                    unsafe {
                        *npl_io = n as u32;
                        *pl_io = arr;
                    }
                }
            }
        }
    }
    let _ = unsafe { sift_pg_mcxt_switch(prev) };
    let mut da = F2ScopeArgs::default();
    da.u[0] = 5;
    da.p[0] = scx;
    let _ = unsafe { pg_a(10, &mut da, err) };
    st_loop
}

pub(crate) unsafe fn sift_pg_pck2_iter_diff_live(
    old: *const c_void,
    live: *const SiftScopePairMapC,
    resumed: bool,
    start_member: i64,
    cb: unsafe extern "C" fn(*mut c_void, i64, i64, u64, u64),
    arg: *mut c_void,
    op_out: *mut u64,
    np_out: *mut u64,
    has_iter_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *has_iter_out = false };
    let mut oi: *mut c_void = ptr::null_mut();
    let st = unsafe {
        host_try_copy(
            || {
                let m = &*old.cast::<SiftScopeMetaC>();
                oi = if resumed {
                    crate::f2::cube::api_core::sift_pck2_iter_open_from(
                        &m.pair_ckpt_v2,
                        start_member,
                    )
                    .cast()
                } else {
                    crate::f2::cube::api_build::sift_scope_member_iter_open(m).cast()
                };
            },
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let nkeys = unsafe { (*(old.cast::<SiftScopeMetaC>())).hdr.nkeys };
    if oi.is_null() && nkeys != 0 {
        return SiftStatus::Ok;
    }
    let mut ni: *mut c_void = ptr::null_mut();
    let st2 = unsafe {
        host_try_copy(
            || {
                ni = if resumed {
                    crate::f2::cube::api_io::sift_spm_iter_open_from(live, start_member).cast()
                } else {
                    crate::f2::cube::api_io::sift_spm_iter_open(live).cast()
                };
                crate::f2::cube::api_core::sift_pair_iter_diff(
                    oi.cast(),
                    ni.cast(),
                    cb as usize as *const c_void,
                    arg,
                    op_out,
                    np_out,
                );
            },
            err,
        )
    };
    for it in [oi, ni] {
        if !it.is_null() {
            let mut ca = F2ScopeArgs::default();
            ca.u[0] = 16;
            ca.p[0] = it;
            let _ = unsafe { pg_b(20, &mut ca, err) };
        }
    }
    if st2 == SiftStatus::Ok {
        unsafe { *has_iter_out = true };
    }
    st2
}

pub(crate) unsafe fn sift_pg_fileset_init_files(
    cx: *mut c_void,
    fs: *mut c_void,
    cb: *mut c_void,
    mem_out: *mut i32,
    keys_out: *mut i32,
    ords_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ia = F2ScopeArgs::default();
    ia.p[0] = fs;
    ia.p[1] = cb;
    ia.p[2] = cx;
    ia.u[1] = 1;
    let st = unsafe { pg_a(21, &mut ia, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let names = [c"members".as_ptr(), c"keys".as_ptr(), c"ordinals".as_ptr()];
    let outs = [mem_out, keys_out, ords_out];
    for (nm, out) in names.into_iter().zip(outs) {
        let mut fa = F2ScopeArgs::default();
        fa.u[0] = 1;
        fa.p[..2].copy_from_slice(&[fs, nm.cast_mut().cast()]);
        // SAFETY: resolves column attnum via `pg_a` op 21/1.
        let st2 = unsafe { pg_a(21, &mut fa, err) };
        if st2 != SiftStatus::Ok {
            return st2;
        }
        // SAFETY: `out` is valid for writes.
        unsafe { *out = fa.i[0] as i32 };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_fileset_open_files(
    fs: *mut c_void,
    mem_out: *mut i32,
    keys_out: *mut i32,
    ords_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let names = [c"members".as_ptr(), c"keys".as_ptr(), c"ordinals".as_ptr()];
    let outs = [mem_out, keys_out, ords_out];
    let mut any_bad = false;
    for (nm, out) in names.into_iter().zip(outs) {
        let mut fa = F2ScopeArgs::default();
        fa.u[0] = 2;
        fa.p[0] = fs;
        fa.p[1] = nm.cast_mut().cast();
        let st = unsafe { pg_a(21, &mut fa, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let fd = fa.i[0] as i32;
        unsafe { *out = fd };
        if fd < 0 {
            any_bad = true;
        }
    }
    if any_bad {
        return unsafe {
            pg_err_a(
                13,
                c"could not open scope pair pages".as_ptr().cast(),
                ptr::null(),
                0,
                0,
                0,
                err,
            )
        };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_pg_file_rw(
    f: i32,
    buf: *mut c_void,
    len: usize,
    off: i64,
    is_write: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 3;
    a.p[0] = buf;
    a.u[1] = len as u64;
    a.u[3] = u64::from(is_write);
    a.i[0] = i64::from(f);
    a.i[1] = off;
    unsafe { pg_a(21, &mut a, err) }
}
