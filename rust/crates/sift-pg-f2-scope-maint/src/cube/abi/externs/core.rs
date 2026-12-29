#![allow(clippy::too_many_arguments, clippy::missing_safety_doc)]
use crate::cube::abi::*;
use crate::f2::cube::abi::pg::{cube, cube_reads};
use crate::f2::cube::palloc;
pub use crate::pg::externs::{sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset};
use core::ptr;
#[inline]
pub unsafe fn sift_f2a_bytes_read(
    sec: *const crate::cube::abi::SiftScopeSectionC,
    off: u64,
    len: u64,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        cube::sift_pg_cube_scope_bytes_read(sec.cast_mut().cast(), dst.cast(), off, len, err)
    })
}
#[inline]
pub unsafe fn sift_f2a_bytes_view(
    sec: *const crate::cube::abi::SiftScopeSectionC,
    off: u64,
    len: u64,
    owned: *mut *mut c_char,
    out_ptr: *mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a_ptr2: *mut u8 = core::ptr::null_mut();
        let st = unsafe {
            cube::sift_pg_cube_scope_bytes_view(
                sec.cast_mut().cast(),
                owned.cast(),
                (&raw mut a_ptr2).cast(),
                off,
                len,
                err,
            )
        };
        if st == SiftStatus::Ok {
            unsafe { *out_ptr = a_ptr2.cast() };
        }
        st
    })
}
#[inline]
pub unsafe fn sift_f2a_scope_write(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    src: *const u8,
    len: u64,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        cube::sift_pg_cube_scope_write(out.cast(), src.cast_mut().cast(), len, err)
    })
}
#[inline]
pub unsafe fn sift_f2a_scope_write_pad(
    out: *mut crate::cube::abi::SiftScopeWriteC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe { cube::sift_pg_cube_scope_write_pad(out.cast(), err) })
}
#[inline]
pub unsafe fn sift_f2a_call_keep_part(
    keep: SiftKeepPartFnC,
    arg: *mut c_void,
    part_gen: u64,
    res_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a_flag0: bool = Default::default();
        let st = unsafe {
            cube::sift_pg_cube_value(
                ((keep as usize) as *mut u8).cast(),
                arg,
                part_gen,
                &raw mut a_flag0,
                err,
            )
        };
        if st == SiftStatus::Ok {
            *res_out = a_flag0;
        }
        st
    })
}
#[inline]
pub unsafe fn sift_f2a_probe_meta(
    probe: *const c_void,
    nsingle: &mut u32,
    repeat: &mut bool,
    has_multi: &mut bool,
    lazy_keys: &mut bool,
    first_multi: &mut i64,
    has_lower_bound: &mut bool,
    has_lookup_member: &mut bool,
    has_range_hits: &mut bool,
) {
    let mut a_index0: i64 = Default::default();
    let mut a_number0: u32 = Default::default();
    let mut a_number1: u32 = Default::default();
    let mut a_flag0: bool = Default::default();
    let mut a_flag1: bool = Default::default();
    let mut a_flag2: bool = Default::default();
    unsafe {
        cube_reads::sift_pg_cube_read_quiet(
            probe.cast_mut(),
            &raw mut a_index0,
            &raw mut a_number0,
            &raw mut a_number1,
            &raw mut a_flag0,
            &raw mut a_flag1,
            &raw mut a_flag2,
            Default::default(),
        );
        *nsingle = a_number0;
        *repeat = a_flag0;
        *has_multi = a_flag1;
        *lazy_keys = a_flag2;
        *first_multi = a_index0;
        *has_lower_bound = (a_number1 & 1) != 0;
        *has_lookup_member = (a_number1 & 2) != 0;
        *has_range_hits = (a_number1 & 4) != 0;
    }
}
#[inline]
pub unsafe fn sift_f2a_probe_bump_lookups(probe: *mut c_void) {
    let mut a_index0: i64 = Default::default();
    let mut a_number0: u32 = Default::default();
    let mut a_number1: u32 = Default::default();
    let mut a_flag0: bool = false;
    let mut a_flag1: bool = false;
    let mut a_flag2: bool = false;
    unsafe {
        cube_reads::sift_pg_cube_read_quiet(
            probe,
            &raw mut a_index0,
            &raw mut a_number0,
            &raw mut a_number1,
            &raw mut a_flag0,
            &raw mut a_flag1,
            &raw mut a_flag2,
            true,
        )
    };
}
#[inline]
pub unsafe fn sift_f2a_probe_member_at(
    probe: *const c_void,
    pos: u32,
    out: *mut SiftScopeMemberSpanC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a_ptr1: *mut u8 = out.cast();
        unsafe {
            cube::sift_pg_cube_member_at(
                probe.cast_mut().cast(),
                (&raw mut a_ptr1).cast(),
                pos,
                err,
            )
        }
    })
}
#[inline]
pub unsafe fn sift_f2a_probe_ordinal_at(
    probe: *const c_void,
    pos: u64,
    out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a_number2: u32 = Default::default();
        let st = unsafe {
            cube::sift_pg_cube_ordinal_at(probe.cast_mut().cast(), pos, &raw mut a_number2, err)
        };
        if st == SiftStatus::Ok {
            unsafe { *out = a_number2 };
        }
        st
    })
}
#[inline]
pub unsafe fn sift_f2a_probe_key_at(
    probe: *const c_void,
    pos: u32,
    out: *mut i64,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a_index0: i64 = Default::default();
        let st = unsafe {
            cube::sift_pg_cube_key_at(probe.cast_mut().cast(), &raw mut a_index0, pos, err)
        };
        if st == SiftStatus::Ok {
            unsafe { *out = a_index0 };
        }
        st
    })
}
#[inline]
pub unsafe fn sift_f2a_probe_lower_bound(
    probe: *const c_void,
    member: i64,
    out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a_number2: u32 = Default::default();
        let st = unsafe {
            cube::sift_pg_cube_lower_bound(probe.cast_mut().cast(), member, &raw mut a_number2, err)
        };
        if st == SiftStatus::Ok {
            unsafe { *out = a_number2 };
        }
        st
    })
}
#[inline]
pub unsafe fn sift_f2a_probe_lookup_member(
    probe: *const c_void,
    member: i64,
    first: *mut u64,
    end: *mut u64,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let (mut start, mut limit, mut found) = (0, 0, false);
        let st = unsafe {
            cube::sift_pg_cube_lookup_member(
                probe.cast_mut().cast(),
                member,
                &mut start,
                &mut limit,
                &mut found,
                err,
            )
        };
        if st == SiftStatus::Ok {
            unsafe { (*first, *end, *found_out) = (start, limit, found) };
        }
        st
    })
}
#[inline]
pub unsafe fn sift_f2a_probe_range_hits(
    probe: *const c_void,
    lo: i64,
    hi: i64,
    hit_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a_flag0: bool = Default::default();
        unsafe {
            {
                let status = cube::sift_pg_cube_range_hits(
                    probe.cast_mut().cast(),
                    lo,
                    hi,
                    &raw mut a_flag0,
                    err,
                );
                if status == sift_abi::SiftStatus::Ok {
                    *hit_out = a_flag0;
                }
                status
            }
        }
    })
}
#[inline]
pub unsafe fn sift_f2a_probe_close(probe: *mut c_void) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe { cube::sift_pg_cube_close(probe.cast(), err) })
}
#[inline]
pub unsafe fn sift_f2a_opt_dir_read_footer(
    opt_dir: *const c_void,
    expect_magic: u32,
    ft: *mut SiftScopeOptStreamFooterC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut ok = false;
        let st = unsafe {
            cube::sift_pg_cube_opt_dir_read_footer(
                opt_dir.cast_mut().cast(),
                ft.cast(),
                expect_magic,
                &raw mut ok,
                err,
            )
        };
        if st == SiftStatus::Ok {
            *ok_out = ok;
        }
        st
    })
}
#[inline]
pub unsafe fn sift_f2a_opt_stream_verify_ranges(
    dir_sec: *const c_void,
    ft: *const SiftScopeOptStreamFooterC,
    pay_end: u64,
    off_out: *mut u64,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let (mut offset, mut valid) = (0, false);
        let st = unsafe {
            cube::sift_pg_cube_opt_stream_verify_ranges(
                dir_sec.cast_mut().cast(),
                ft.cast_mut().cast(),
                pay_end,
                &mut offset,
                &mut valid,
                err,
            )
        };
        if st == SiftStatus::Ok {
            unsafe { (*off_out, *ok_out) = (offset, valid) };
        }
        st
    })
}
#[inline]
pub unsafe fn sift_f2a_v3_key_is_part_local(
    meta: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a_flag0: bool = Default::default();
        unsafe {
            {
                let status = cube::sift_pg_cube_v3_key_is_part_local(
                    meta.cast_mut().cast(),
                    key_ord,
                    &raw mut a_flag0,
                    err,
                );
                if status == sift_abi::SiftStatus::Ok {
                    *out = a_flag0;
                }
                status
            }
        }
    })
}
unsafe fn fit_excl_mask(
    meta: *const crate::cube::abi::SiftScopeMetaC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    res: Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let st = crate::status_of(err, res);
        crate::status_of(err, f2a_fit_cube_if_ok(meta, out, ok_out, st))
    })
}
#[inline]
pub unsafe fn sift_f2a_scope_excl_cube_mask(
    meta: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    month: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        fit_excl_mask(
            meta,
            out,
            ok_out,
            crate::f2::cube::object_excl::sift_rs_f2a_scope_excl_cube_mask_stored(
                meta, key_ord, month, need, out, ok_out,
            ),
        )
    }
}
#[inline]
pub unsafe fn sift_f2a_scope_excl_year_cube_mask(
    meta: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        fit_excl_mask(
            meta,
            out,
            ok_out,
            crate::f2::cube::object_excl::sift_rs_f2a_scope_excl_year_cube_mask_stored(
                meta, key_ord, year, need, out, ok_out,
            ),
        )
    }
}
#[repr(C)]
struct V3ColCtx {
    parts: *mut SiftScopePartMapEntryC,
    owners: *mut u64,
    nparts: u32,
    cap: u32,
    collecting_owners: bool,
}
unsafe extern "C" fn v3_collect_append(arg: *mut c_void, bytes: *const c_void, n: u64) {
    unsafe {
        let c = &mut *arg.cast::<V3ColCtx>();
        let esz = if c.collecting_owners {
            core::mem::size_of::<u64>()
        } else {
            core::mem::size_of::<SiftScopePartMapEntryC>()
        };
        let add = (n as usize / esz) as u32;
        sift_f2a_phase_visit_v3(2);
        if add == 0 || c.nparts.saturating_add(add) > c.cap {
            return;
        }
        if c.collecting_owners {
            ptr::copy_nonoverlapping(
                bytes.cast::<u8>(),
                c.owners.add(c.nparts as usize).cast::<u8>(),
                (add as usize) * esz,
            );
        } else {
            ptr::copy_nonoverlapping(
                bytes.cast::<u8>(),
                c.parts.add(c.nparts as usize).cast::<u8>(),
                (add as usize) * esz,
            );
        }
        c.nparts += add;
    }
}
pub unsafe fn sift_f2a_emit_v3_part_dir_inputs(
    em_v: *const SiftEmitC,
    hdr_v: *const SiftScopeMetaHeaderC,
    parts_out: *mut *const SiftScopePartMapEntryC,
    owners_out: *mut *const u64,
    phys_first_out: *mut *const u32,
    nparts_out: *mut u32,
    max_part_gen_out: *mut u64,
    meta_epoch_out: *mut u64,
    pcontrib_sec_out: *mut *const crate::cube::abi::SiftScopeSectionC,
    owned_parts_out: *mut *mut SiftScopePartMapEntryC,
    owned_owners_out: *mut *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let em = &*em_v;
        let hdr = &*hdr_v;
        *owned_parts_out = ptr::null_mut();
        *owned_owners_out = ptr::null_mut();
        *nparts_out = hdr.nparts;
        *max_part_gen_out = hdr.max_part_gen;
        *meta_epoch_out = hdr.meta_epoch;
        *pcontrib_sec_out = (&raw const em.part_contrib);
        if !em.source.is_null() {
            let cap = hdr.nparts.max(1);
            let parts = palloc(
                (cap as usize) * core::mem::size_of::<SiftScopePartMapEntryC>(),
                false,
            )
            .cast::<SiftScopePartMapEntryC>();
            let owners = palloc((cap as usize) * core::mem::size_of::<u64>(), false).cast::<u64>();
            if parts.is_null() || owners.is_null() {
                return Err(crate::err_of(SiftStatus::ErrOom, "palloc failed"));
            }
            #[allow(unused_assignments)]
            let mut col = V3ColCtx {
                parts,
                owners,
                nparts: 0,
                cap,
                collecting_owners: false,
            };
            let col_ptr = &raw mut col;
            let mut cw = crate::f2::cube::empty_write();
            cw.append = (v3_collect_append as *const ()).cast();
            cw.arg = col_ptr.cast();
            crate::call_host_ptr(|err| {
                cube::sift_pg_cube_write(em.source.cast_mut().cast(), (&raw mut cw).cast(), err)
            })?;
            (*col_ptr).nparts = 0;
            (*col_ptr).collecting_owners = true;
            crate::call_host_ptr(|err| {
                cube::sift_pg_cube_write_owners(
                    em.source.cast_mut().cast(),
                    (&raw mut cw).cast(),
                    err,
                )
            })?;
            *parts_out = parts.cast_const();
            *owners_out = owners.cast_const();
            *phys_first_out = ptr::null();
            *owned_parts_out = parts;
            *owned_owners_out = owners;
            return Ok(());
        }
        *parts_out = em.parts;
        *owners_out = em.part_owners;
        *phys_first_out = em.part_phys_first;
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_scope_index_check(i: u32, n: u32) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe { cube::sift_pg_cube_scope_index_check(i, n, err) })
}
#[inline]
pub unsafe fn sift_f2a_scope_root_at(
    meta: *const crate::cube::abi::SiftScopeMetaC,
    ord: u32,
    out: *mut SiftScopeL2RootC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        cube::sift_pg_cube_scope_root_at(meta.cast_mut().cast(), out.cast(), ord, err)
    })
}
#[inline]
pub unsafe fn sift_f2a_scope_node_at(
    meta: *const crate::cube::abi::SiftScopeMetaC,
    idx: u32,
    out: *mut SiftScopeL1NodeC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        cube::sift_pg_cube_scope_node_at(meta.cast_mut().cast(), out.cast(), idx, err)
    })
}
#[inline]
pub unsafe fn sift_f2a_scope_part_at(
    meta: *const crate::cube::abi::SiftScopeMetaC,
    idx: u32,
    out: *mut SiftScopePartMapEntryC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        cube::sift_pg_cube_scope_part_at(meta.cast_mut().cast(), out.cast(), idx, err)
    })
}
#[inline]
pub unsafe fn sift_f2a_gran_source_head(
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    g: u32,
    out: *mut SiftScopeGranHeadC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        cube::sift_pg_cube_memory_context_switch_to(
            src.cast_mut().cast(),
            out.cast(),
            Default::default(),
            g,
            err,
        )
    })
}
#[inline]
pub unsafe fn sift_f2a_allocset_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
    out: &mut *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::cube::abi::pg::write_on_success(out, |ctx| {
            cube::sift_pg_cube_mem_allocset_create(
                parent.cast(),
                name.cast_mut().cast(),
                ctx.cast(),
                err,
            )
        })
    })
}
#[inline]
pub unsafe fn sift_f2a_mcxt_switch(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    unsafe { sift_pg_base::pg::mcxt::mcxt_switch(cx.cast()).cast() }
}
#[inline]
pub unsafe fn sift_f2a_gran_source_runs(
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    out: *mut SiftEntHomeC,
    caller: *mut HostMemCtx,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::cube::abi::pg::write_on_success(n_out, |count| {
            crate::status_of(
                err,
                sift_f2a_gran_source_runs_opt(src, gidx, out, caller, &mut false, count),
            )
        })
    })
}
#[inline]
pub unsafe fn sift_f2a_meta_route_info(
    meta: *const SiftScopeMetaC,
    ent_route: &mut *const SiftScopeSectionC,
    member_keys: &mut *const SiftScopeSectionC,
    pair_ckpt_v2: &mut *const SiftScopeSectionC,
    flags: &mut u32,
) {
    unsafe {
        let m = &*meta;
        *ent_route = &raw const m.ent_route;
        *member_keys = &raw const m.member_keys;
        *pair_ckpt_v2 = &raw const m.pair_ckpt_v2;
        *flags = m.hdr.flags;
    }
}
#[inline]
pub unsafe fn sift_f2a_temp_file_limit() -> u64 {
    unsafe { i64::from(temp_file_limit) as u64 }
}
#[inline]
pub fn sift_f2a_derived_classify_leaf(
    l1_ok: bool,
    has_delta: bool,
    has_dv: bool,
    has_rel: bool,
) -> u32 {
    let inp = crate::f2::preagg::common::CSiftDerivedLeafInput {
        pruned: false,
        has_derived: l1_ok,
        live_enabled: false,
        has_prior_cd: false,
        cd_matches: false,
        prior_cd_ready: false,
        has_col_delta: has_delta,
        has_dv_delta: has_dv,
        has_rel_edit: has_rel,
        baseline_valid: false,
        delta_bounded: false,
    };
    crate::f2::preagg::common::sift_derived_classify_leaf(&inp)
}
#[inline]
pub unsafe fn sift_f2a_ent_added_cube(
    e: *const sift_abi::HostScopeEntity,
    key: i64,
    span: SiftScopeSpanC,
    out: *mut SiftScopeCubeAccC,
    has_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a_flag0: bool = Default::default();
        let st = unsafe {
            cube::sift_pg_cube_added_cube(
                e.cast_mut().cast(),
                (&raw const span).cast_mut().cast(),
                out.cast(),
                key,
                &raw mut a_flag0,
                err,
            )
        };
        *has_out = st == SiftStatus::Ok && a_flag0;
        st
    })
}
#[inline]
pub unsafe fn sift_f2a_ent_dead_count(
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    nrows: *mut u32,
    dead_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a_number2: u32 = Default::default();
        let st = unsafe {
            cube::sift_pg_cube_dead_count(
                e.cast_mut().cast(),
                nrows.cast(),
                gidx,
                &raw mut a_number2,
                err,
            )
        };
        *dead_out = if st == SiftStatus::Ok { a_number2 } else { 0 };
        st
    })
}
#[inline]
pub unsafe fn sift_f2a_ent_granule_rows(
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    rows: *mut SiftScopeRowsFullC,
    dead_out: *mut *const u8,
    map_out: *mut *const SiftScopeDictMapC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        cube::sift_pg_cube_granule_rows(
            e.cast_mut().cast(),
            rows.cast(),
            dead_out.cast(),
            map_out.cast(),
            gidx,
            err,
        )
    })
}
#[inline]
pub unsafe fn sift_f2a_ent_member_cubes(
    e: *const sift_abi::HostScopeEntity,
    members: *const i64,
    nmembers: u32,
    span: SiftScopeSpanC,
    out: *mut SiftScopeCubeAccC,
    has: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        cube::sift_pg_cube_members_cubes(
            e.cast_mut().cast(),
            members.cast_mut().cast(),
            (&raw const span).cast_mut().cast(),
            out.cast(),
            has.cast(),
            nmembers,
            err,
        )
    })
}
#[inline]
pub unsafe fn sift_f2a_ent_old_owns(
    e: *const sift_abi::HostScopeEntity,
    member: i64,
    key: i64,
    answered: &mut bool,
    owns_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a_flag0: bool = Default::default();
        let mut a_flag1: bool = Default::default();
        let st = unsafe {
            cube::sift_pg_cube_old_owns(
                e.cast_mut().cast(),
                member,
                key,
                &raw mut a_flag0,
                &raw mut a_flag1,
                err,
            )
        };
        *answered = st == SiftStatus::Ok && a_flag0;
        *owns_out = st == SiftStatus::Ok && a_flag1;
        st
    })
}
#[inline]
pub unsafe fn sift_f2a_ent_owns(
    e: *const sift_abi::HostScopeEntity,
    member: i64,
    key: i64,
    owns_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a_flag0: bool = Default::default();
        let st = unsafe {
            cube::sift_pg_cube_owns(e.cast_mut().cast(), member, key, &raw mut a_flag0, err)
        };
        if st == SiftStatus::Ok {
            *owns_out = a_flag0;
        }
        st
    })
}
#[inline]
pub unsafe fn sift_f2a_ent_part_dirty(
    e: *const sift_abi::HostScopeEntity,
    part_gen: u64,
    dirty_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a_flag0: bool = Default::default();
        let st = unsafe {
            cube::sift_pg_cube_part_dirty(e.cast_mut().cast(), part_gen, &raw mut a_flag0, err)
        };
        *dirty_out = st == SiftStatus::Ok && a_flag0;
        st
    })
}
#[inline]
pub unsafe fn sift_f2a_ent_strides(
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    st_out: *mut *const SiftTimeStrideC,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        *st_out = ptr::null();
        crate::cube::abi::pg::write_count(n_out, |count| {
            cube::sift_pg_cube_strides(e.cast_mut().cast(), st_out.cast(), gidx, count, err)
        })
    })
}
#[inline]
pub unsafe fn sift_f2a_meta_overlay_info(
    meta: *const crate::cube::abi::SiftScopeMetaC,
    flags_out: &mut u32,
    slot_cut_out: &mut *const [f64; 2],
) {
    let mut a_ptr1 = core::ptr::null_mut();
    let mut a_number1: u32 = Default::default();
    unsafe {
        cube_reads::sift_pg_cube_read_hdr(
            meta.cast_mut().cast(),
            &raw mut a_ptr1,
            &raw mut a_number1,
        );
        *flags_out = a_number1;
        *slot_cut_out = a_ptr1.cast();
    }
}
#[inline]
pub unsafe fn sift_f2a_mcxt_delete(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        let mut eb = SiftErrBuf::uninit_header();
        let _ = unsafe { sift_host_pg_mcxt_delete(cx, eb.as_mut_ptr()) };
    }
}
#[inline]
pub unsafe fn sift_f2a_mcxt_reset(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        let mut eb = SiftErrBuf::uninit_header();
        let _ = unsafe { sift_host_pg_mcxt_reset(cx, eb.as_mut_ptr()) };
    }
}
