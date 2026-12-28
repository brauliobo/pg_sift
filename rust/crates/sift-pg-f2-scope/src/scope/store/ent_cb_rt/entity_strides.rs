use super::*;
use crate::scope::store::dims::slot_ent::{SiftRsF2bEntScanRingArgs, SiftRsF2bEntScanStrideArgs};
use crate::scope::store::ent_rt::DecodeSelArgs;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::zero::FromZeros;
pub(super) unsafe fn stride_rows(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
) -> *const CScopeRowsFull {
    unsafe {
        let slot_idx = s_ptr.offset_from((*p_ptr).s) as i32;
        let (dec_slot, dec_g, dec_rows) = (
            parts_field::<i32>(p_ptr, OFF_PARTS_DEC_SLOT),
            parts_field::<u32>(p_ptr, OFF_PARTS_DEC_G),
            parts_field::<CScopeRowsFull>(p_ptr, OFF_PARTS_DEC_ROWS),
        );
        if *dec_slot != slot_idx || *dec_g != g {
            with_reset_child_cx(p_ptr, OFF_PARTS_DCX2, c"sift scope stride granule", || {
                ptr::write_bytes(dec_rows, 0, 1);
                decode_sel(DecodeSelArgs {
                    p_ptr,
                    s_ptr,
                    g,
                    at: ptr::null(),
                    nat: 0,
                    need: SIFT_F2S_NEED_MEMBER | SIFT_F2S_NEED_TIME,
                    dflags: 0,
                    r_ptr: dec_rows,
                });
            });
            *dec_slot = slot_idx;
            *dec_g = g;
        }
        dec_rows
    }
}
unsafe extern "C" fn ent_strides(arg: *mut c_void, gidx: u32, out: *mut *const CTimeStride) -> u32 {
    unsafe {
        let p_ptr = arg.cast::<CScopeParts>();
        let p = &*p_ptr;
        let sc = &*p.sc.cast::<CScopeCfgFull>();
        let mut g = 0u32;
        let s = sift_f2s_slot_of(p_ptr, gidx, &mut g);
        let (mut tc0, mut tc1, mut time_col) = (0i32, 0i32, 0i32);
        sift_pg_w5a_store_time_cols(p.store.cast(), &mut tc0, &mut tc1, &mut time_col);
        let (mut st, mut n) = (ptr::null_mut::<CTimeStride>(), 0i32);
        pg_rs_call(p.rel, |eb| {
            let cx = match ensure_parts_cx(p_ptr, OFF_PARTS_SCX, c"sift scope strides", eb) {
                Ok(c) => c,
                Err(st) => return st,
            };
            crate::try_status!(sift_host_pg_mcxt_reset(cx, eb));
            let old = sift_pg_mcxt_switch(cx);
            let status = (|| -> SiftStatus {
                if time_col == sc.time_leaf + 1 {
                    let part = slot_part_open(p_ptr, s);
                    crate::try_status!(sift_pg_w5a_part_read_tstride(
                        p.rel, part, g, &mut st, &mut n, eb
                    ));
                }
                if st.is_null() {
                    let r = &*stride_rows(p_ptr, s, g);
                    st = crate::f2::scope::store::common::host_alloc_cur(
                        SIFT_GRANULE_STRIDES * size_of::<CTimeStride>(),
                        false,
                        eb,
                    )
                    .cast();
                    if st.is_null() {
                        return SiftStatus::ErrOom;
                    }
                    sift_pg_w5a_tstride_build(r.time, r.time_null, r.n, st, &mut n, eb)
                } else {
                    if sc.time_unit != 1 {
                        sift_rs_f2b_scale_tstrides_inplace(
                            st.cast(),
                            n.max(0) as u32,
                            size_of::<CTimeStride>(),
                            offset_of!(CTimeStride, time_min),
                            offset_of!(CTimeStride, time_max),
                            sc.time_unit,
                        );
                    }
                    SiftStatus::Ok
                }
            })();
            let _ = sift_pg_mcxt_switch(old);
            status
        });
        *out = st;
        n.max(0) as u32
    }
}
unsafe fn ent_owns_cb(
    arg: *mut c_void,
    member: i64,
    key: i64,
    owns_out: *mut bool,
    _err: *mut sift_abi::SiftErrBuf,
) -> SiftStatus {
    unsafe { *owns_out = sift_f2s_owns(arg.cast(), member, key) };
    SiftStatus::Ok
}
unsafe extern "C" fn ent_scan_stride(
    arg: *mut c_void,
    gidx: u32,
    stride: u32,
    impure: bool,
    key: i64,
    out: *mut c_void,
) -> u32 {
    unsafe {
        let p_ptr = arg.cast::<CScopeParts>();
        let mut g = 0u32;
        let s = sift_f2s_slot_of(p_ptr, gidx, &mut g);
        let mut dead = ptr::null();
        let nd = sift_f2s_granule_excl(p_ptr, s, g, &mut dead);
        let r = &*stride_rows(p_ptr, s, g);
        let mut n = 0u32;
        crate::pg_result((*p_ptr).rel, || {
            sift_rs_f2b_ent_scan_stride(SiftRsF2bEntScanStrideArgs {
                gidx,
                stride,
                impure,
                key,
                n: r.n,
                times: r.time,
                time_null: r.time_null,
                excluded: r.excluded,
                dead,
                ndead: nd,
                members: r.member,
                member_null: r.member_null,
                owns_cb: ent_owns_cb,
                owns_arg: arg,
                out: out.cast(),
                n_out: &mut n,
            })
        });
        n
    }
}
unsafe extern "C" fn ent_any_dirty(arg: *mut c_void) -> bool {
    unsafe { (*arg.cast::<CScopeParts>()).any_dirty }
}
unsafe extern "C" fn ent_part_dirty(arg: *mut c_void, part_gen: u64) -> bool {
    unsafe {
        let p = arg.cast::<CScopeParts>();
        let s = sift_f2s_slot_of_gen(p, part_gen);
        !s.is_null() && sift_f2s_slot_dirty(p, s.cast())
    }
}
unsafe extern "C" fn ent_dead_count(arg: *mut c_void, gidx: u32, nrows: *mut u32) -> u32 {
    unsafe {
        let p_ptr = arg.cast::<CScopeParts>();
        let mut g = 0u32;
        let s = sift_f2s_slot_of(p_ptr, gidx, &mut g);
        let mut rows = ptr::null();
        *nrows = u32::from((*sift_f2s_slot_gdesc(p_ptr, s, g)).nrows)
            - sift_f2s_absorbed_count(p_ptr, s.cast(), g);
        sift_f2s_granule_gone(p_ptr, s, g, &mut rows)
    }
}
unsafe extern "C" fn ent_dead_rows(
    arg: *mut c_void,
    gidx: u32,
    r_out: *mut CScopeRowsFull,
    map: *mut *const c_void,
) {
    unsafe {
        let p_ptr = arg.cast::<CScopeParts>();
        let (p, dcx_slot, dr_slot) = (
            &*p_ptr,
            parts_field::<*mut c_void>(p_ptr, OFF_PARTS_DCX),
            parts_field::<*mut *mut CScopeRowsFull>(p_ptr, OFF_PARTS_DEAD_ROWS),
        );
        if (*dr_slot).is_null() {
            let p_cx = sift_pg_mcxt_of(p_ptr);
            let last = &*p.s.add((p.n - 1) as usize);
            let tot = (last.base + last.ng) as usize;
            pg_rs_call(p.rel, |eb| {
                crate::try_status!(sift_pg_mcxt_create(
                    p_cx,
                    c"sift scope dead rows".as_ptr(),
                    false,
                    dcx_slot.cast(),
                    eb,
                ));
                let arr = sift_host_alloc(
                    (*dcx_slot).cast(),
                    ptr::null_mut(),
                    tot.max(1) * size_of::<*mut CScopeRowsFull>(),
                    0,
                    true,
                    eb,
                );
                if arr.is_null() {
                    return SiftStatus::ErrOom;
                }
                *dr_slot = arr.cast();
                SiftStatus::Ok
            });
        }
        let entry = (*dr_slot).add(gidx as usize);
        if (*entry).is_null() {
            let mut g = 0u32;
            let s = sift_f2s_slot_of(p_ptr, gidx, &mut g);
            let mut ords = ptr::null();
            let nd = sift_f2s_granule_gone(p_ptr, s, g, &mut ords);
            let few = nd * 8 < u32::from((*sift_f2s_slot_gdesc(p_ptr, s, g)).nrows);
            let mut gcx: *mut sift_abi::HostMemCtx = ptr::null_mut();
            pg_rs_call(p.rel, |eb| {
                gcx = match reset_parts_gcx(p_ptr, eb) {
                    Ok(c) => c,
                    Err(st) => return st,
                };
                SiftStatus::Ok
            });
            let old = sift_pg_mcxt_switch(gcx);
            let mut all: CScopeRowsFull = FromZeros::new_zeroed();
            all.want_filter = p.meta_excl_covered;
            decode_sel(DecodeSelArgs {
                p_ptr,
                s_ptr: s,
                g,
                at: if few { ords } else { ptr::null() },
                nat: if few { nd } else { 0 },
                need: SIFT_F2S_NEED_ALL,
                dflags: 0,
                r_ptr: &mut all,
            });
            let _ = sift_pg_mcxt_switch((*dcx_slot).cast());
            let sc = &*p.sc.cast::<CScopeCfgFull>();
            let mut gathered = ptr::null_mut();
            crate::pg_result(p.rel, || {
                sift_rs_f2b_gather_dead_rows(
                    (&raw const all).cast(),
                    opt_slice(ords, nd as usize),
                    nd,
                    few,
                    sc.shape.ndims,
                    sc.shape.nmeas,
                    &mut gathered,
                )
            });
            let _ = sift_pg_mcxt_switch(old);
            *entry = gathered.cast();
        }
        *r_out = **entry;
        *map = ptr::null();
    }
}
unsafe extern "C" fn ent_granule_rows(
    arg: *mut c_void,
    gidx: u32,
    r_ptr: *mut CScopeRowsFull,
    dead: *mut *const u8,
    map: *mut *const c_void,
) {
    unsafe {
        let p_ptr = arg.cast::<CScopeParts>();
        let sc = &*(*p_ptr).sc.cast::<CScopeCfgFull>();
        let mut g = 0u32;
        let s = sift_f2s_slot_of(p_ptr, gidx, &mut g);
        let mut ords = ptr::null();
        let nd = sift_f2s_granule_gone(p_ptr, s, g, &mut ords);
        with_reset_gcx(p_ptr, || {
            (*r_ptr).want_extra = 0;
            *dead = ptr::null();
            if !(*r_ptr).span.is_null() && sc.time_leaf >= 0 {
                sift_f2s_span_rows(p_ptr.cast(), s.cast(), g, r_ptr.cast(), ords, nd, dead);
            } else {
                decode_sel(DecodeSelArgs {
                    p_ptr,
                    s_ptr: s,
                    g,
                    at: ptr::null(),
                    nat: 0,
                    need: SIFT_F2S_NEED_ALL,
                    dflags: 0,
                    r_ptr,
                });
                if nd > 0 {
                    let mut flags: *mut u8 = ptr::null_mut();
                    pg_rs_call((*p_ptr).rel, |eb| {
                        flags = crate::f2::scope::store::common::host_alloc_cur(
                            (*r_ptr).n.max(1) as usize,
                            false,
                            eb,
                        )
                        .cast();
                        if flags.is_null() {
                            SiftStatus::ErrOom
                        } else {
                            SiftStatus::Ok
                        }
                    });
                    sift_rs_f2b_mark_dead_flags(
                        opt_slice(ords, nd as usize),
                        opt_slice_mut(flags, (*r_ptr).n as usize),
                        (*r_ptr).n,
                    );
                    *dead = flags;
                }
            }
        });
        *map = ptr::null();
    }
}
unsafe extern "C" fn ent_granule_cube(
    arg: *mut c_void,
    gidx: u32,
    month: i32,
    out: *mut SiftScopeCubeAccC,
    map: *mut *const c_void,
) -> bool {
    unsafe {
        let p_ptr = arg.cast::<CScopeParts>();
        let sc = &*(*p_ptr).sc.cast::<CScopeCfgFull>();
        let mut g = 0u32;
        let s = sift_f2s_slot_of(p_ptr, gidx, &mut g);
        *map = ptr::null();
        let mut r: CScopeRowsFull = FromZeros::new_zeroed();
        with_reset_gcx(p_ptr, || {
            decode_sel(DecodeSelArgs {
                p_ptr,
                s_ptr: s,
                g,
                at: ptr::null(),
                nat: 0,
                need: SIFT_F2S_NEED_ALL,
                dflags: 0,
                r_ptr: &mut r,
            })
        });
        let mut sel = vec![0u32; r.n.max(1) as usize];
        let nsel = sift_rs_f2b_select_granule_cube_rows(
            r.n,
            month,
            r.excluded,
            opt_slice(r.time, r.n as usize),
            opt_slice(r.time_null, r.n as usize),
            opt_slice_mut(sel.as_mut_ptr(), r.n as usize),
        );
        sift_scube_init(out, sc.shape);
        for &idx in sel.iter().take(nsel as usize) {
            sift_scube_add_row(out, &r, idx, ptr::null(), sc.bin_cut.as_ptr());
        }
        if (*out).row_count > 0 {
            return true;
        }
        sift_scube_free(out);
        false
    }
}
unsafe extern "C" fn ent_ring_zone(
    arg: *mut c_void,
    gidx: u32,
    ring: u32,
    min: *mut i64,
    max: *mut i64,
) -> bool {
    unsafe {
        let p_ptr = arg.cast::<CScopeParts>();
        let sc = &*(*p_ptr).sc.cast::<CScopeCfgFull>();
        let mut g = 0u32;
        let s = sift_f2s_slot_of(p_ptr, gidx, &mut g);
        let idx = (ring - 1) as usize;
        let z = sift_f2s_slot_zone(p_ptr, s, sc.ring_leaf[idx], g);
        if (z.flags & SIFT_ZONE_NONE) != 0 {
            return false;
        }
        *min = scale_time_i64(z.lo_bits as i64, sc.ring_unit[idx]);
        *max = scale_time_i64(z.hi_bits as i64, sc.ring_unit[idx]);
        true
    }
}
unsafe extern "C" fn ent_scan_ring(
    arg: *mut c_void,
    gidx: u32,
    ring: u32,
    impure: bool,
    key: i64,
    lo: i64,
    hi: i64,
    out: *mut c_void,
) -> u32 {
    unsafe {
        let p_ptr = arg.cast::<CScopeParts>();
        let mut g = 0u32;
        let s = sift_f2s_slot_of(p_ptr, gidx, &mut g);
        let mut gone = ptr::null();
        let ng = sift_f2s_granule_excl(p_ptr, s, g, &mut gone);
        with_reset_gcx(p_ptr, || {
            let mut r: CScopeRowsFull = FromZeros::new_zeroed();
            r.want_extra = 1u8 << (ring - 1);
            let mut n = 0u32;
            decode_sel(DecodeSelArgs {
                p_ptr,
                s_ptr: s,
                g,
                at: ptr::null(),
                nat: 0,
                need: if impure { SIFT_F2S_NEED_MEMBER } else { 0 },
                dflags: 0,
                r_ptr: &mut r,
            });
            crate::pg_result((*p_ptr).rel, || {
                sift_rs_f2b_ent_scan_ring(SiftRsF2bEntScanRingArgs {
                    gidx,
                    impure,
                    key,
                    lo,
                    hi,
                    n: r.n,
                    vals: r.extra[(ring - 1) as usize],
                    val_null: r.extra_null[(ring - 1) as usize],
                    excluded: r.excluded,
                    gone,
                    ngone: ng,
                    members: r.member,
                    member_null: r.member_null,
                    owns_cb: ent_owns_cb,
                    owns_arg: arg,
                    out: out.cast(),
                    n_out: &mut n,
                })
            });
            n
        })
    }
}
pub(crate) unsafe fn sift_f2s_entity(p_ptr: *mut CScopeParts) -> CScopeEntityFull {
    let p = unsafe { &*p_ptr };
    CScopeEntityFull {
        arg: p_ptr.cast(),
        live: (ent_live as *const u8).cast(),
        strides: (ent_strides as *const u8).cast(),
        scan_stride: (ent_scan_stride as *const u8).cast(),
        member_cube: (sift_f2s_member_cube as *const u8).cast(),
        part_dirty: (ent_part_dirty as *const u8).cast(),
        dead_count: (ent_dead_count as *const u8).cast(),
        dead_rows: (ent_dead_rows as *const u8).cast(),
        granule_rows: (ent_granule_rows as *const u8).cast(),
        granule_cube: (ent_granule_cube as *const u8).cast(),
        owns: (ent_owns as *const u8).cast(),
        ring_zone: (ent_ring_zone as *const u8).cast(),
        scan_ring: (ent_scan_ring as *const u8).cast(),
        added_cube: if !p.added.is_null() {
            (sift_f2s_added_cube as *const u8).cast()
        } else {
            ptr::null()
        },
        added_months: if !p.added.is_null() {
            (sift_f2s_added_months as *const u8).cast()
        } else {
            ptr::null()
        },
        gone_cube: (sift_f2s_gone_cube as *const u8).cast(),
        owns_count: (ent_owns_count as *const u8).cast(),
        members_cubes: (sift_f2s_members_cubes as *const u8).cast(),
        old_owns: if !p.pm_object.is_null() {
            (ent_old_owns as *const u8).cast()
        } else {
            ptr::null()
        },
        any_dirty: (ent_any_dirty as *const u8).cast(),
        meta_excl_covered: p.meta_excl_covered,
        _pad: [0; 7],
    }
}
