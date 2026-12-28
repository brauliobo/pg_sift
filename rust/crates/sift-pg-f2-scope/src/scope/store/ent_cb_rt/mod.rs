#![allow(private_interfaces)]
use sift_abi::handles::SiftScopeDictMap;
mod entity_strides;
pub(crate) use self::entity_strides::*;
pub(super) use super::absorb::{sift_f2s_absorbed_count, sift_f2s_view_counts_cells};
pub(super) use super::ent_rt::{
    DEC_BATCH, DEC_MEMBER_FIRST, DEC_REUSE_MEMBER, SIFT_F2S_NEED_ALL, SIFT_F2S_NEED_MEMBER,
    SIFT_F2S_NEED_TIME, decode_sel, parts_pairs, sift_f2s_has_row, sift_f2s_owns,
};
pub(super) use super::members_scan_rt::{sift_f2s_member_cube, sift_f2s_members_cubes};
pub(super) use super::ops_api::{sift_f2s_member_mask, sift_f2s_span_rows};
pub(super) use super::pg_leaf::{sift_pg_mcxt_create, sift_pg_mcxt_switch};
pub(super) use super::route_reader::sift_rs_f2b_i64_in_sorted;
pub(super) use super::sibling_preagg_rt::sift_f2s_part_preagg;
pub(super) use super::slot_abi::{
    CScopeEntityFull, CScopeGranCube, CScopeGranHead, CScopeGranSourceFull, CScopeRowsFull,
    CScopeZone, CSiftZone, CTimeStride, OFF_PARTS_ALL, OFF_PARTS_CUBE_LIVE, OFF_PARTS_DAYS,
    OFF_PARTS_DCX, OFF_PARTS_DCX2, OFF_PARTS_DEAD_ROWS, OFF_PARTS_DEC_G, OFF_PARTS_DEC_ROWS,
    OFF_PARTS_DEC_SLOT, OFF_PARTS_HAS_LAST_GIDX, OFF_PARTS_HAS_MEM_GIDX, OFF_PARTS_LAST_CX,
    OFF_PARTS_LAST_GIDX, OFF_PARTS_LAST_ROWS, OFF_PARTS_LAST_VIEW, OFF_PARTS_MEM_CX,
    OFF_PARTS_MEM_GIDX, OFF_PARTS_MEM_N, OFF_PARTS_MEM_NULLS, OFF_PARTS_MEM_VALS, OFF_PARTS_MONTHS,
    OFF_PARTS_SCX, ensure_parts_cx, parts_field, reset_parts_gcx, scale_time_i64,
    sift_pg_w5a_part_read_tstride, sift_pg_w5a_store_time_cols, sift_pg_w5a_tstride_build,
    slot_part_open,
};
pub(super) use super::slot_meta_rt::{
    sift_f2s_granule_excl, sift_f2s_granule_gone, sift_f2s_preagg_single_day, sift_f2s_slot_gdesc,
    sift_f2s_slot_zone,
};
pub(super) use super::slot_rt::{sift_f2s_slot_of, sift_f2s_slot_of_gen};
pub(super) use super::structs::{CScopeParts, CScopeSlot};
pub(super) use crate::c::sift_host_alloc;
pub(super) use crate::f2::consts::SIFT_GRANULE_STRIDES;
pub(super) use crate::f2::cube::abi::{SiftScopeCubeAccC, SiftScopeOwnersC, SiftScopeShapeC};
pub(crate) use crate::f2::cube::api_io::sift_scube_init;
pub(super) use crate::f2::cube::cube::{
    sift_scube_clear, sift_scube_free, sift_smonth_clear, sift_smonth_init,
};
pub(super) use crate::f2::cube::dayblock::{sift_sday_clear, sift_sday_init};
pub(super) use crate::f2::cube::pairmap::{
    sift_rs_f2a_spm_key_of, sift_rs_f2a_spm_next, sift_rs_f2a_spm_owners, sift_rs_f2a_spm_owns_key,
    sift_rs_f2a_spm_primary_key,
};
pub(super) use crate::scope::store::cfg::structs::CScopeCfgFull;
pub(super) use crate::scope::store::delta::api::{sift_f2s_gone_cube, sift_f2s_slot_dirty};
pub(super) use crate::scope::store::delta::rt::{sift_host_pg_mcxt_reset, sift_pg_mcxt_of};
pub(super) use crate::scope::store::dims::ent_slot::{
    sift_rs_f2b_dedup_nonnull_i64, sift_rs_f2b_mark_dead_flags, sift_rs_f2b_tail_ring_topk,
};
pub(super) use crate::scope::store::dims::slot_ent::{
    sift_rs_f2b_ent_owns_count_mem, sift_rs_f2b_ent_scan_ring, sift_rs_f2b_ent_scan_stride,
    sift_rs_f2b_gather_dead_rows, sift_rs_f2b_scale_tstrides_inplace,
    sift_rs_f2b_select_granule_cube_rows,
};
pub(super) use crate::scope::store::over::rt::{sift_f2s_added_cube, sift_f2s_added_months};
pub(super) use core::ffi::c_void;
pub(super) use core::mem::{offset_of, size_of};
pub(super) use core::ptr;
pub(super) use sift_abi::SiftStatus;
pub(super) use sift_abi::format::SIFT_ZONE_NONE;
pub(super) use sift_pg_base::pg::frame::pg_rs_call;
#[inline]
unsafe fn sift_scube_add_rows(
    a: *mut SiftScopeCubeAccC,
    r: *const CScopeRowsFull,
    sel: *const u16,
    n: u32,
    map: *const SiftScopeDictMap,
    cuts: *const [f64; 2],
) {
    unsafe {
        crate::f2::cube::api_io::sift_scube_add_rows(a, r.cast(), sel.cast(), n, map.cast(), cuts)
    }
}
#[inline]
pub(crate) unsafe fn sift_scube_add_row(
    a: *mut SiftScopeCubeAccC,
    r: *const CScopeRowsFull,
    i: u32,
    map: *const c_void,
    cuts: *const [f64; 2],
) {
    unsafe { crate::f2::cube::api_io::sift_scube_add_row(a, r.cast(), i, map.cast(), cuts) }
}
#[inline]
unsafe fn sift_smonth_add_rows(
    t: *mut c_void,
    shape: SiftScopeShapeC,
    r: *const CScopeRowsFull,
    sel: *const u16,
    n: u32,
    map: *const c_void,
    cuts: *const [f64; 2],
) {
    unsafe {
        crate::f2::cube::api_io::sift_smonth_add_rows(
            t.cast(),
            shape,
            r.cast(),
            sel.cast(),
            n,
            map.cast(),
            cuts,
        )
    }
}
#[inline]
unsafe fn sift_sday_add_rows(
    t: *mut c_void,
    shape: SiftScopeShapeC,
    r: *const CScopeRowsFull,
    sel: *const u16,
    n: u32,
    map: *const c_void,
    cuts: *const [f64; 2],
) {
    unsafe {
        crate::f2::cube::api_io::sift_sday_add_rows(
            t.cast(),
            shape,
            r.cast(),
            sel.cast(),
            n,
            map.cast(),
            cuts,
        )
    }
}
pub(super) unsafe fn with_reset_gcx<R>(p_ptr: *mut CScopeParts, f: impl FnOnce() -> R) -> R {
    let mut gcx: *mut sift_abi::HostMemCtx = ptr::null_mut();
    unsafe {
        pg_rs_call((*p_ptr).rel, |eb| {
            gcx = match reset_parts_gcx(p_ptr, eb) {
                Ok(c) => c,
                Err(st) => return st,
            };
            SiftStatus::Ok
        });
        let old = sift_pg_mcxt_switch(gcx);
        let res = f();
        let _ = sift_pg_mcxt_switch(old);
        res
    }
}
pub(super) unsafe fn with_reset_child_cx(
    p_ptr: *mut CScopeParts,
    off: usize,
    name: &'static core::ffi::CStr,
    f: impl FnOnce(),
) {
    let mut cx: *mut sift_abi::HostMemCtx = ptr::null_mut();
    unsafe {
        pg_rs_call((*p_ptr).rel, |eb| {
            cx = match ensure_parts_cx(p_ptr, off, name, eb) {
                Ok(c) => c,
                Err(st) => return st,
            };
            sift_host_pg_mcxt_reset(cx, eb)
        });
        let old = sift_pg_mcxt_switch(cx);
        f();
        let _ = sift_pg_mcxt_switch(old);
    }
}
#[inline]
pub(super) fn zone_of(z: &CSiftZone, unit: i64) -> CScopeZone {
    CScopeZone {
        min: scale_time_i64(z.lo_bits as i64, unit),
        max: scale_time_i64(z.hi_bits as i64, unit),
        nnull: z.nnull,
        has_min_max: (z.flags & SIFT_ZONE_NONE) == 0,
        _pad: [0; 3],
    }
}
unsafe extern "C" fn src_head(arg: *mut c_void, gidx: u32, h_ptr: *mut CScopeGranHead) {
    unsafe {
        let p_ptr = arg.cast::<CScopeParts>();
        let p = &*p_ptr;
        let sc = &*p.sc.cast::<CScopeCfgFull>();
        let mut g = 0u32;
        let s = sift_f2s_slot_of(p_ptr, gidx, &mut g);
        let mz = sift_f2s_slot_zone(p_ptr, s, sc.member_leaf, g);
        ptr::write_bytes(h_ptr, 0, 1);
        let h = &mut *h_ptr;
        h.nrows = u32::from((*sift_f2s_slot_gdesc(p_ptr, s, g)).nrows);
        h.member = zone_of(&mz, 1);
        h.nabsorbed = sift_f2s_absorbed_count(p_ptr, s.cast(), g);
        if sc.time_leaf >= 0 {
            let tz = sift_f2s_slot_zone(p_ptr, s, sc.time_leaf, g);
            h.time = zone_of(&tz, sc.time_unit);
        }
        if p.excl_leaf >= 0 {
            let ez = sift_f2s_slot_zone(p_ptr, s, p.excl_leaf, g);
            h.has_filter_zone = true;
            h.filter = zone_of(&ez, 1);
        }
        for q in 1..(sc.nrings.max(0) as usize).min(4) {
            let rz = sift_f2s_slot_zone(p_ptr, s, sc.ring_leaf[q - 1], g);
            h.extra_topk[q - 1] = zone_of(&rz, sc.ring_unit[q - 1]);
        }
    }
}
unsafe extern "C" fn src_cube(arg: *mut c_void, gidx: u32, c: *mut CScopeGranCube) {
    unsafe {
        let p_ptr = arg.cast::<CScopeParts>();
        let p = &*p_ptr;
        let sc = &*p.sc.cast::<CScopeCfgFull>();
        let mut g = 0u32;
        let s = sift_f2s_slot_of(p_ptr, gidx, &mut g);
        let p_cx = sift_pg_mcxt_of(p_ptr);
        let old_cx = sift_pg_mcxt_switch(p_cx);
        #[cfg(feature = "testing")]
        if !p.build.is_null()
            && !p.pm.is_null()
            && !super::slot_abi::sift_pg_w5a_scope_build_em_live(p.build)
        {
            let mz = sift_f2s_slot_zone(p_ptr, s, sc.member_leaf, g);
            if (mz.flags & SIFT_ZONE_NONE) == 0
                && mz.nnull == 0
                && mz.lo_bits == mz.hi_bits
                && !super::ent_rt::with_probe_quiet(p, || {
                    super::slot_rt::sift_f2s_member_owned(&*p_ptr, mz.lo_bits as i64)
                })
            {
                super::slot_abi::count_sparse_cube_read();
            }
        }
        let (all_p, months_p, days_p) = (
            parts_field::<SiftScopeCubeAccC>(p_ptr, OFF_PARTS_ALL),
            parts_field::<c_void>(p_ptr, OFF_PARTS_MONTHS),
            parts_field::<c_void>(p_ptr, OFF_PARTS_DAYS),
        );
        let live = parts_field::<bool>(p_ptr, OFF_PARTS_CUBE_LIVE);
        if *live {
            sift_scube_clear(all_p);
            sift_smonth_clear(months_p.cast());
            sift_sday_clear(days_p.cast());
        } else {
            sift_scube_init(all_p, sc.shape);
            sift_smonth_init(months_p.cast());
            sift_sday_init(days_p.cast());
            *live = true;
        }
        let used_preagg = sift_f2s_absorbed_count(p_ptr, s.cast(), g) == 0
            && !sift_f2s_view_counts_cells(p_ptr.cast(), s.cast())
            && sift_f2s_preagg_single_day(p_ptr, s, g, all_p, months_p, days_p);
        if !used_preagg {
            let (has_last, last_g, last_v) = (
                parts_field::<bool>(p_ptr, OFF_PARTS_HAS_LAST_GIDX),
                parts_field::<u32>(p_ptr, OFF_PARTS_LAST_GIDX),
                parts_field::<i32>(p_ptr, OFF_PARTS_LAST_VIEW),
            );
            let last_r = parts_field::<CScopeRowsFull>(p_ptr, OFF_PARTS_LAST_ROWS);
            if !*has_last || *last_g != gidx || *last_v != p.view {
                with_reset_child_cx(p_ptr, OFF_PARTS_LAST_CX, c"sift scope last granule", || {
                    ptr::write_bytes(last_r, 0, 1);
                    (*last_r).want_extra = if sc.nrings > 1 {
                        ((1u32 << (sc.nrings - 1)) - 1) as u8
                    } else {
                        0
                    };
                    (*last_r).want_filter = p.excl_leaf >= 0;
                    decode_sel(crate::scope::store::ent_rt::DecodeSelArgs {
                        p_ptr,
                        s_ptr: s,
                        g,
                        at: ptr::null(),
                        nat: 0,
                        need: SIFT_F2S_NEED_ALL,
                        dflags: DEC_BATCH | DEC_REUSE_MEMBER,
                        r_ptr: last_r,
                    });
                });
                *last_g = gidx;
                *last_v = p.view;
                *has_last = true;
            }
            let n = (*last_r).n;
            sift_scube_add_rows(
                all_p,
                last_r,
                ptr::null(),
                n,
                ptr::null(),
                sc.bin_cut.as_ptr(),
            );
            if sc.time_leaf >= 0 {
                sift_smonth_add_rows(
                    months_p,
                    sc.shape,
                    last_r,
                    ptr::null(),
                    n,
                    ptr::null(),
                    sc.bin_cut.as_ptr(),
                );
                sift_sday_add_rows(
                    days_p,
                    sc.shape,
                    last_r,
                    ptr::null(),
                    n,
                    ptr::null(),
                    sc.bin_cut.as_ptr(),
                );
            }
        }
        let _ = sift_pg_mcxt_switch(old_cx);
        *c = CScopeGranCube {
            all: all_p,
            months: months_p,
            days: days_p,
            _pad: 0,
        };
    }
}
unsafe extern "C" fn src_rows(
    arg: *mut c_void,
    gidx: u32,
    r: *mut CScopeRowsFull,
    map: *mut *const c_void,
) {
    unsafe {
        let p_ptr = arg.cast::<CScopeParts>();
        let mut g = 0u32;
        let s = sift_f2s_slot_of(p_ptr, gidx, &mut g);
        with_reset_gcx(p_ptr, || {
            decode_sel(crate::scope::store::ent_rt::DecodeSelArgs {
                p_ptr,
                s_ptr: s,
                g,
                at: ptr::null(),
                nat: 0,
                need: SIFT_F2S_NEED_ALL,
                dflags: DEC_BATCH | DEC_REUSE_MEMBER | DEC_MEMBER_FIRST,
                r_ptr: r,
            });
        });
        *map = ptr::null();
    }
}
unsafe extern "C" fn src_tail_ring(
    arg: *mut c_void,
    gidx: u32,
    ring: u32,
    max: u32,
    out: *mut c_void,
) -> u32 {
    unsafe {
        let p_ptr = arg.cast::<CScopeParts>();
        let mut g = 0u32;
        let s = sift_f2s_slot_of(p_ptr, gidx, &mut g);
        with_reset_gcx(p_ptr, || {
            let mut r: CScopeRowsFull = core::mem::zeroed();
            r.want_extra = if ring > 0 { 1u8 << (ring - 1) } else { 0 };
            let has_last = *parts_field::<bool>(p_ptr, OFF_PARTS_HAS_LAST_GIDX);
            let last_g = *parts_field::<u32>(p_ptr, OFF_PARTS_LAST_GIDX);
            let last_r = &*parts_field::<CScopeRowsFull>(p_ptr, OFF_PARTS_LAST_ROWS);
            if has_last
                && last_g == gidx
                && (ring == 0 || (last_r.want_extra & (1u8 << (ring - 1))) != 0)
            {
                r = *last_r;
            } else {
                decode_sel(crate::scope::store::ent_rt::DecodeSelArgs {
                    p_ptr,
                    s_ptr: s,
                    g,
                    at: ptr::null(),
                    nat: 0,
                    need: if ring == 0 { SIFT_F2S_NEED_TIME } else { 0 },
                    dflags: 0,
                    r_ptr: &mut r,
                });
            }
            let (vals, nulls) = if ring == 0 {
                (r.time, r.time_null)
            } else {
                (
                    r.extra[(ring - 1) as usize],
                    r.extra_null[(ring - 1) as usize],
                )
            };
            sift_rs_f2b_tail_ring_topk(
                sift_pg_base::guard::opt_slice(vals, r.n as usize),
                sift_pg_base::guard::opt_slice(nulls, r.n as usize),
                r.n,
                max,
                out.cast(),
            )
        })
    }
}
pub(crate) use crate::f2::scope::store::build_rt::CEntHome;
pub(crate) unsafe extern "C" fn src_runs(arg: *mut c_void, gidx: u32, out: *mut CEntHome) -> u32 {
    unsafe {
        let p_ptr = arg.cast::<CScopeParts>();
        let p = &*p_ptr;
        let sc = &*p.sc.cast::<CScopeCfgFull>();
        let mut g = 0u32;
        let s = sift_f2s_slot_of(p_ptr, gidx, &mut g);
        let pm = parts_pairs(p_ptr);
        let z = sift_f2s_slot_zone(p_ptr, s, sc.member_leaf, g);
        if (z.flags & SIFT_ZONE_NONE) == 0 && z.nnull == 0 && z.lo_bits == z.hi_bits {
            let (mut key, mut multi) = (0i64, false);
            pg_rs_call(p.rel, |eb| {
                sift_rs_f2a_spm_primary_key(pm, z.lo_bits as i64, &mut multi, &mut key, eb)
            });
            *out = CEntHome {
                entity_id: z.lo_bits as i64,
                home: key,
            };
            return 1;
        }
        let has_m = parts_field::<bool>(p_ptr, OFF_PARTS_HAS_MEM_GIDX);
        let mem_g = parts_field::<u32>(p_ptr, OFF_PARTS_MEM_GIDX);
        if !*has_m || *mem_g != gidx {
            let mut r: CScopeRowsFull = core::mem::zeroed();
            with_reset_child_cx(p_ptr, OFF_PARTS_MEM_CX, c"sift scope member", || {
                decode_sel(crate::scope::store::ent_rt::DecodeSelArgs {
                    p_ptr,
                    s_ptr: s,
                    g,
                    at: ptr::null(),
                    nat: 0,
                    need: SIFT_F2S_NEED_MEMBER,
                    dflags: if !p.build.is_null() { DEC_BATCH } else { 0 },
                    r_ptr: &mut r,
                });
            });
            *has_m = !r.member.is_null();
            *mem_g = gidx;
            *parts_field::<u32>(p_ptr, OFF_PARTS_MEM_N) = r.n;
            *parts_field::<*const i64>(p_ptr, OFF_PARTS_MEM_VALS) = r.member;
            *parts_field::<*const u8>(p_ptr, OFF_PARTS_MEM_NULLS) = r.member_null;
        }
        let mem_n = *parts_field::<u32>(p_ptr, OFF_PARTS_MEM_N);
        let mut m_buf = vec![0i64; mem_n.max(1) as usize];
        let n = sift_rs_f2b_dedup_nonnull_i64(
            *parts_field::<*const i64>(p_ptr, OFF_PARTS_MEM_VALS),
            *parts_field::<*const u8>(p_ptr, OFF_PARTS_MEM_NULLS),
            mem_n,
            m_buf.as_mut_ptr(),
        );
        pg_rs_call(p.rel, |eb| {
            for i in 0..n as usize {
                let (mut key, mut multi) = (0i64, false);
                crate::try_status!(sift_rs_f2a_spm_primary_key(
                    pm, m_buf[i], &mut multi, &mut key, eb
                ));
                *out.add(i) = CEntHome {
                    entity_id: m_buf[i],
                    home: key,
                };
            }
            SiftStatus::Ok
        });
        n
    }
}
pub(crate) unsafe fn sift_f2s_source(p: *mut CScopeParts) -> CScopeGranSourceFull {
    CScopeGranSourceFull {
        arg: p.cast(),
        head: (src_head as *const u8).cast(),
        cube: (src_cube as *const u8).cast(),
        tail_ring: (src_tail_ring as *const u8).cast(),
        rows: (src_rows as *const u8).cast(),
        runs: (src_runs as *const u8).cast(),
        member_mask: (sift_f2s_member_mask as *const u8).cast(),
        part_preagg: (sift_f2s_part_preagg as *const u8).cast(),
    }
}
unsafe extern "C" fn ent_live(arg: *mut c_void, gidx: u32, row: u32) -> bool {
    unsafe {
        let p_ptr = arg.cast::<CScopeParts>();
        let mut g = 0u32;
        let s = sift_f2s_slot_of(p_ptr, gidx, &mut g);
        let mut rows = ptr::null();
        let n = sift_f2s_granule_gone(p_ptr, s, g, &mut rows);
        !sift_f2s_has_row(sift_pg_base::guard::opt_slice(rows, n as usize), row)
    }
}
unsafe extern "C" fn ent_owns(arg: *mut c_void, member: i64, key: i64) -> bool {
    unsafe { sift_f2s_owns(arg.cast(), member, key) }
}
unsafe extern "C" fn ent_old_owns(
    arg: *mut c_void,
    member: i64,
    key: i64,
    owns: *mut bool,
) -> bool {
    unsafe {
        let p = &*arg.cast::<CScopeParts>();
        if p.npair_unknown > 0
            && sift_rs_f2b_i64_in_sorted(
                sift_pg_base::guard::opt_slice(p.pair_unknown, p.npair_unknown as usize),
                member,
            )
        {
            return false;
        }
        let mut res = false;
        pg_rs_call(p.rel, |eb| {
            sift_rs_f2a_spm_owns_key(p.pm_object.cast(), member, key, &mut res, eb)
        });
        *owns = res;
        true
    }
}
pub(crate) unsafe extern "C" fn ent_owns_count(
    arg: *mut c_void,
    member: i64,
    keys: *const i64,
    nkeys: u32,
    semi: bool,
) -> u32 {
    unsafe {
        let p_ptr = arg.cast::<CScopeParts>();
        let pm_ptr = parts_pairs(p_ptr);
        let pm = &*pm_ptr;
        if pm.probe.is_null() && pm.base.is_null() {
            return sift_rs_f2b_ent_owns_count_mem(
                crate::scope::store::dims::slot_ent::SiftRsF2bEntOwnsCountMemArgs {
                    member_ids: sift_pg_base::guard::opt_slice(pm.member_ids, pm.nmembers as usize),
                    nmembers: pm.nmembers,
                    offsets: sift_pg_base::guard::opt_slice(pm.offsets, pm.nmembers as usize + 1),
                    key_ordinals: sift_pg_base::guard::opt_slice(
                        pm.key_ordinals,
                        pm.npairs as usize,
                    ),
                    scope_keys: sift_pg_base::guard::opt_slice(pm.scope_keys, pm.nkeys as usize),
                    member,
                    keys: sift_pg_base::guard::opt_slice(keys, nkeys as usize),
                    nkeys,
                    semi,
                },
            );
        }
        let mut owners = 0u32;
        pg_rs_call((*p_ptr).rel, |eb| {
            let mut it: SiftScopeOwnersC = core::mem::zeroed();
            crate::try_status!(sift_rs_f2a_spm_owners(pm_ptr, member, &mut it, eb));
            if it.end - it.pos <= u64::from(nkeys) {
                while !(semi && owners > 0) {
                    let (mut ord, mut has) = (0u32, false);
                    crate::try_status!(sift_rs_f2a_spm_next(&mut it, &mut ord, &mut has, eb));
                    if !has {
                        break;
                    }
                    let mut k = 0i64;
                    crate::try_status!(sift_rs_f2a_spm_key_of(pm_ptr, ord, &mut k, eb));
                    if sift_rs_f2b_i64_in_sorted(
                        sift_pg_base::guard::opt_slice(keys, nkeys as usize),
                        k,
                    ) {
                        owners += 1;
                    }
                }
            } else {
                for j in 0..nkeys as usize {
                    if semi && owners > 0 {
                        break;
                    }
                    let mut hit = false;
                    crate::try_status!(sift_rs_f2a_spm_owns_key(
                        pm_ptr,
                        member,
                        *keys.add(j),
                        &mut hit,
                        eb
                    ));
                    if hit {
                        owners += 1;
                    }
                }
            }
            SiftStatus::Ok
        });
        owners
    }
}
