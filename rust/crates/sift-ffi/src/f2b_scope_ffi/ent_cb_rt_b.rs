//! Split continuation of `ent_cb_rt.rs`.

#![allow(unused_imports)]
use super::*;

pub(super) unsafe fn stride_rows(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
) -> *const CScopeRowsFull {
    let slot_idx = unsafe { s_ptr.offset_from((*p_ptr).s) as i32 };
    let dec_slot = unsafe { parts_field::<i32>(p_ptr, OFF_PARTS_DEC_SLOT) };
    let dec_g = unsafe { parts_field::<u32>(p_ptr, OFF_PARTS_DEC_G) };
    let dec_rows = unsafe { parts_field::<CScopeRowsFull>(p_ptr, OFF_PARTS_DEC_ROWS) };
    if unsafe { *dec_slot != slot_idx || *dec_g != g } {
        unsafe {
            with_reset_child_cx(p_ptr, OFF_PARTS_DCX2, c"sift scope stride granule", || {
                ptr::write_bytes(dec_rows, 0, 1);
                decode_sel(
                    p_ptr,
                    s_ptr,
                    g,
                    ptr::null(),
                    0,
                    SIFT_F2S_NEED_MEMBER | SIFT_F2S_NEED_TIME,
                    0,
                    dec_rows,
                );
            });
            *dec_slot = slot_idx;
            *dec_g = g;
        }
    }
    dec_rows
}

unsafe extern "C" fn ent_strides(arg: *mut c_void, gidx: u32, out: *mut *const CTimeStride) -> u32 {
    let p_ptr = arg.cast::<CScopeParts>();
    let p = unsafe { &*p_ptr };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let mut g = 0u32;
    let s = unsafe { sift_f2s_slot_of(p_ptr, gidx, &mut g) };
    let (mut tc0, mut tc1, mut time_col) = (0i32, 0i32, 0i32);
    unsafe { sift_pg_w5a_store_time_cols(p.store.cast(), &mut tc0, &mut tc1, &mut time_col) };
    let (mut st, mut n) = (ptr::null_mut::<CTimeStride>(), 0i32);
    unsafe {
        pg_rs_call(p.rel, |eb| {
            let cx = match ensure_parts_cx(p_ptr, OFF_PARTS_SCX, c"sift scope strides", eb) {
                Ok(c) => c,
                Err(st) => return st,
            };
            let rs = sift_host_pg_mcxt_reset(cx.cast(), eb);
            if rs != SiftStatus::Ok {
                return rs;
            }
            let old = sift_pg_mcxt_switch(cx);
            let status = (|| -> SiftStatus {
                if time_col == sc.time_leaf + 1 {
                    let part = slot_part_open(p_ptr, s);
                    let rs = sift_pg_w5a_part_read_tstride(p.rel, part, g, &mut st, &mut n, eb);
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                }
                if st.is_null() {
                    let r = &*stride_rows(p_ptr, s, g);
                    st = sift_host_alloc(
                        ptr::null_mut(),
                        ptr::null_mut(),
                        SIFT_GRANULE_STRIDES * size_of::<CTimeStride>(),
                        0,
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
    }
    n.max(0) as u32
}

unsafe extern "C" fn ent_owns_cb(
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
    let p_ptr = arg.cast::<CScopeParts>();
    let mut g = 0u32;
    let s = unsafe { sift_f2s_slot_of(p_ptr, gidx, &mut g) };
    let mut dead: *const u16 = ptr::null();
    let nd = unsafe { sift_f2s_granule_excl(p_ptr, s, g, &mut dead) };
    let r = unsafe { &*stride_rows(p_ptr, s, g) };
    let mut n = 0u32;
    unsafe {
        pg_rs_call((*p_ptr).rel, |eb| {
            sift_rs_f2b_ent_scan_stride(
                gidx,
                stride,
                impure,
                key,
                r.n,
                r.time,
                r.time_null,
                r.excluded,
                dead,
                nd,
                r.member,
                r.member_null,
                ent_owns_cb,
                arg,
                out.cast(),
                &mut n,
                eb,
            )
        });
    }
    n
}

unsafe extern "C" fn ent_any_dirty(arg: *mut c_void) -> bool {
    unsafe { (*arg.cast::<CScopeParts>()).any_dirty }
}

unsafe extern "C" fn ent_part_dirty(arg: *mut c_void, part_gen: u64) -> bool {
    let p = arg.cast::<CScopeParts>();
    let s = unsafe { sift_f2s_slot_of_gen(p, part_gen) };
    !s.is_null() && unsafe { sift_f2s_slot_dirty(p.cast(), s.cast()) }
}

unsafe extern "C" fn ent_dead_count(arg: *mut c_void, gidx: u32, nrows: *mut u32) -> u32 {
    let p_ptr = arg.cast::<CScopeParts>();
    let mut g = 0u32;
    let s = unsafe { sift_f2s_slot_of(p_ptr, gidx, &mut g) };
    let mut rows: *const u16 = ptr::null();
    unsafe {
        *nrows = u32::from((*sift_f2s_slot_gdesc(p_ptr, s, g)).nrows)
            - sift_f2s_absorbed_count(p_ptr.cast(), s.cast(), g);
        sift_f2s_granule_gone(p_ptr, s, g, &mut rows)
    }
}

unsafe extern "C" fn ent_dead_rows(
    arg: *mut c_void,
    gidx: u32,
    r_out: *mut CScopeRowsFull,
    map: *mut *const c_void,
) {
    let p_ptr = arg.cast::<CScopeParts>();
    let p = unsafe { &*p_ptr };
    let dcx_slot = unsafe { parts_field::<*mut c_void>(p_ptr, OFF_PARTS_DCX) };
    let dr_slot = unsafe { parts_field::<*mut *mut CScopeRowsFull>(p_ptr, OFF_PARTS_DEAD_ROWS) };
    if unsafe { (*dr_slot).is_null() } {
        let p_cx = unsafe { sift_pg_mcxt_of(p_ptr.cast()) };
        let last = unsafe { &*p.s.add((p.n - 1) as usize) };
        let tot = (last.base + last.ng) as usize;
        unsafe {
            pg_rs_call(p.rel, |eb| {
                let rs = sift_pg_mcxt_create(
                    p_cx,
                    c"sift scope dead rows".as_ptr(),
                    false,
                    dcx_slot,
                    eb,
                );
                if rs != SiftStatus::Ok {
                    return rs;
                }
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
    }
    let entry = unsafe { (*dr_slot).add(gidx as usize) };
    if unsafe { (*entry).is_null() } {
        let mut g = 0u32;
        let s = unsafe { sift_f2s_slot_of(p_ptr, gidx, &mut g) };
        let mut ords: *const u16 = ptr::null();
        let nd = unsafe { sift_f2s_granule_gone(p_ptr, s, g, &mut ords) };
        let few = nd * 8 < u32::from(unsafe { (*sift_f2s_slot_gdesc(p_ptr, s, g)).nrows });
        let mut gcx: *mut c_void = ptr::null_mut();
        unsafe {
            pg_rs_call(p.rel, |eb| {
                gcx = match reset_parts_gcx(p_ptr, eb) {
                    Ok(c) => c,
                    Err(st) => return st,
                };
                SiftStatus::Ok
            });
            let old = sift_pg_mcxt_switch(gcx);
            let mut all: CScopeRowsFull = core::mem::zeroed();
            all.want_filter = p.meta_excl_covered;
            decode_sel(
                p_ptr,
                s,
                g,
                if few { ords } else { ptr::null() },
                if few { nd } else { 0 },
                SIFT_F2S_NEED_ALL,
                0,
                &mut all,
            );
            let _ = sift_pg_mcxt_switch(*dcx_slot);
            let sc = &*p.sc.cast::<CScopeCfgFull>();
            let mut gathered: *mut SiftScopeRowsFullC = ptr::null_mut();
            pg_rs_call(p.rel, |eb| {
                sift_rs_f2b_gather_dead_rows(
                    (&raw const all).cast(),
                    ords,
                    nd,
                    few,
                    sc.shape.ndims,
                    sc.shape.nmeas,
                    &mut gathered,
                    eb,
                )
            });
            let _ = sift_pg_mcxt_switch(old);
            *entry = gathered.cast();
        }
    }
    unsafe {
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
    let p_ptr = arg.cast::<CScopeParts>();
    let sc = unsafe { &*(*p_ptr).sc.cast::<CScopeCfgFull>() };
    let mut g = 0u32;
    let s = unsafe { sift_f2s_slot_of(p_ptr, gidx, &mut g) };
    let mut ords: *const u16 = ptr::null();
    let nd = unsafe { sift_f2s_granule_gone(p_ptr, s, g, &mut ords) };
    unsafe {
        with_reset_gcx(p_ptr, || {
            (*r_ptr).want_extra = 0;
            *dead = ptr::null();
            if !(*r_ptr).span.is_null() && sc.time_leaf >= 0 {
                sift_f2s_span_rows(p_ptr.cast(), s.cast(), g, r_ptr.cast(), ords, nd, dead);
            } else {
                decode_sel(p_ptr, s, g, ptr::null(), 0, SIFT_F2S_NEED_ALL, 0, r_ptr);
                if nd > 0 {
                    let mut flags: *mut u8 = ptr::null_mut();
                    pg_rs_call((*p_ptr).rel, |eb| {
                        flags = sift_host_alloc(
                            ptr::null_mut(),
                            ptr::null_mut(),
                            (*r_ptr).n.max(1) as usize,
                            0,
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
                    sift_rs_f2b_mark_dead_flags(ords, nd, flags, (*r_ptr).n);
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
    let p_ptr = arg.cast::<CScopeParts>();
    let sc = unsafe { &*(*p_ptr).sc.cast::<CScopeCfgFull>() };
    let mut g = 0u32;
    let s = unsafe { sift_f2s_slot_of(p_ptr, gidx, &mut g) };
    unsafe { *map = ptr::null() };
    let mut r: CScopeRowsFull = unsafe { core::mem::zeroed() };
    unsafe {
        with_reset_gcx(p_ptr, || {
            decode_sel(p_ptr, s, g, ptr::null(), 0, SIFT_F2S_NEED_ALL, 0, &mut r)
        })
    };
    let mut sel = vec![0u32; r.n.max(1) as usize];
    let nsel = unsafe {
        sift_rs_f2b_select_granule_cube_rows(
            r.n,
            month,
            r.excluded,
            r.time,
            r.time_null,
            sel.as_mut_ptr(),
        )
    };
    unsafe {
        sift_scube_init(out, sc.shape);
        for &idx in sel.iter().take(nsel as usize) {
            sift_scube_add_row(out, &r, idx, ptr::null(), sc.bin_cut.as_ptr());
        }
        if (*out).row_count > 0 {
            return true;
        }
        sift_scube_free(out);
    }
    false
}

unsafe extern "C" fn ent_ring_zone(
    arg: *mut c_void,
    gidx: u32,
    ring: u32,
    min: *mut i64,
    max: *mut i64,
) -> bool {
    let p_ptr = arg.cast::<CScopeParts>();
    let sc = unsafe { &*(*p_ptr).sc.cast::<CScopeCfgFull>() };
    let mut g = 0u32;
    let s = unsafe { sift_f2s_slot_of(p_ptr, gidx, &mut g) };
    let idx = (ring - 1) as usize;
    let z = unsafe { sift_f2s_slot_zone(p_ptr, s, sc.ring_leaf[idx], g) };
    if (z.flags & SIFT_ZONE_NONE) != 0 {
        return false;
    }
    unsafe {
        *min = scale_time_i64(z.min, sc.ring_unit[idx]);
        *max = scale_time_i64(z.max, sc.ring_unit[idx]);
    }
    true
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
    let p_ptr = arg.cast::<CScopeParts>();
    let mut g = 0u32;
    let s = unsafe { sift_f2s_slot_of(p_ptr, gidx, &mut g) };
    let mut gone: *const u16 = ptr::null();
    let ng = unsafe { sift_f2s_granule_excl(p_ptr, s, g, &mut gone) };
    unsafe {
        with_reset_gcx(p_ptr, || {
            let mut r: CScopeRowsFull = core::mem::zeroed();
            r.want_extra = 1u8 << (ring - 1);
            let mut n = 0u32;
            decode_sel(
                p_ptr,
                s,
                g,
                ptr::null(),
                0,
                if impure { SIFT_F2S_NEED_MEMBER } else { 0 },
                0,
                &mut r,
            );
            pg_rs_call((*p_ptr).rel, |eb| {
                sift_rs_f2b_ent_scan_ring(
                    gidx,
                    impure,
                    key,
                    lo,
                    hi,
                    r.n,
                    r.extra[(ring - 1) as usize],
                    r.extra_null[(ring - 1) as usize],
                    r.excluded,
                    gone,
                    ng,
                    r.member,
                    r.member_null,
                    ent_owns_cb,
                    arg,
                    out.cast(),
                    &mut n,
                    eb,
                )
            });
            n
        })
    }
}

/// Replaces `sift_f2s_entity` (`src/col/f2/scope/ent.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_entity(p_ptr: *mut CScopeParts) -> CScopeEntityFull {
    let p = unsafe { &*p_ptr };
    CScopeEntityFull {
        arg: p_ptr.cast(),
        live: ent_live as *const c_void,
        strides: ent_strides as *const c_void,
        scan_stride: ent_scan_stride as *const c_void,
        member_cube: sift_f2s_member_cube as *const c_void,
        part_dirty: ent_part_dirty as *const c_void,
        dead_count: ent_dead_count as *const c_void,
        dead_rows: ent_dead_rows as *const c_void,
        granule_rows: ent_granule_rows as *const c_void,
        granule_cube: ent_granule_cube as *const c_void,
        owns: ent_owns as *const c_void,
        ring_zone: ent_ring_zone as *const c_void,
        scan_ring: ent_scan_ring as *const c_void,
        added_cube: if !p.added.is_null() {
            sift_f2s_added_cube as *const c_void
        } else {
            ptr::null()
        },
        added_months: if !p.added.is_null() {
            sift_f2s_added_months as *const c_void
        } else {
            ptr::null()
        },
        gone_cube: sift_f2s_gone_cube as *const c_void,
        owns_count: ent_owns_count as *const c_void,
        members_cubes: sift_f2s_members_cubes as *const c_void,
        old_owns: if !p.pm_object.is_null() {
            ent_old_owns as *const c_void
        } else {
            ptr::null()
        },
        any_dirty: ent_any_dirty as *const c_void,
        meta_excl_covered: p.meta_excl_covered,
        _pad: [0; 7],
    }
}
