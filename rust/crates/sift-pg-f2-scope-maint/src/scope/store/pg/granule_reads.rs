use crate::scope::store::cfg::structs::{CF2Store, CGranuleView, CPartDict, CPreaggCubesPrefix};
use crate::scope::store::map_cells::{CSiftGranuleDict, CSiftStrCell};
use crate::scope::store::pg::host_try_copy;
use crate::scope::store::slot_abi::{CChainStamp, CTimeStride};
use crate::scope::store::structs::{CScopeDv, CScopeDvGran};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::opt_slice;
pub(crate) unsafe fn sift_pg_w5a_part_read_ranges<R>(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    ranges: *const R,
    n: i32,
    buf: *mut c_char,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_part_read_ranges(
            i64::from(n),
            rel,
            part,
            ranges.cast_mut().cast(),
            buf.cast(),
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_w5a_part_read_nonnull_rows(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    gd: *const CSiftGranuleDesc,
    phys: i32,
    out: *mut u16,
    cap: u32,
    n_out: &mut u16,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut count = 0;
        let status = unsafe {
            crate::scope::store::pg::storage::sift_f2s_pg_part_read_nonnull_rows(
                i64::from(phys),
                rel,
                part,
                gd.cast_mut().cast(),
                out,
                u64::from(cap),
                &mut count,
                err,
            )
        };
        if status == SiftStatus::Ok {
            *n_out = count as u16;
        }
        status
    })
}
pub(crate) unsafe fn sift_pg_w5a_part_read_vers<V>(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    dir: *const CSiftGranuleDesc,
    g: u32,
    out: &mut *mut V,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        part_read_gran_ptr(
            crate::scope::store::pg::storage::sift_f2s_pg_part_read_vers,
            rel,
            part,
            dir.cast(),
            g,
            out,
        )
    }
}
unsafe fn part_read_gran_ptr<V, P, O>(
    f: unsafe extern "C" fn(
        *mut HostRel,
        *mut sift_pg_col::host::types::CSiftPart,
        *mut P,
        u64,
        *mut *mut O,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    dir: *const c_void,
    g: u32,
    out: &mut *mut V,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut ptr_out: *mut O = core::ptr::null_mut();
        let st = unsafe {
            f(
                rel,
                part,
                dir.cast_mut().cast(),
                u64::from(g),
                &raw mut ptr_out,
                err,
            )
        };
        *out = ptr_out.cast();
        st
    })
}
pub(crate) unsafe fn sift_pg_w5a_part_read_tstride(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    g: u32,
    out: &mut *mut CTimeStride,
    n_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_i0: i64 = 0;
        let mut a_p2 = core::ptr::null_mut();
        let st = unsafe {
            crate::scope::store::pg::storage::sift_f2s_pg_part_read_tstride(
                rel,
                part,
                u64::from(g),
                &raw mut a_i0,
                &raw mut a_p2,
                err,
            )
        };

        *out = a_p2.cast();
        *n_out = a_i0 as i32;

        st
    })
}
pub(crate) unsafe fn sift_pg_w6a_part_read_tids(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    dir: *const c_void,
    g: u32,
    out: &mut *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        part_read_gran_ptr(
            crate::scope::store::pg::storage::sift_f2s_pg_part_read_tids,
            rel,
            part,
            dir,
            g,
            out,
        )
    }
}
pub(crate) unsafe fn sift_pg_part_dict_load(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    leaf: i32,
    out: &mut *const CPartDict,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_p2 = core::ptr::null_mut();
        unsafe {
            let st = crate::scope::store::pg::storage::sift_f2s_pg_part_dict_load(
                i64::from(leaf),
                rel,
                part,
                &raw mut a_p2,
                err,
            );
            *out = a_p2.cast();
            st
        }
    })
}
pub(crate) unsafe fn sift_pg_w5a_tier_host_prime(
    rel: *mut HostRel,
    parts: *const *const CSiftPartDesc,
    n: i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_tier_host_prime(
            i64::from(n),
            rel,
            parts.cast_mut().cast(),
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_w4_granule_open_part(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    rec: *const c_char,
    data_len: u32,
    gd: *const CSiftGranuleDesc,
    v_out: *mut CGranuleView,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_granule_open_part(
            rel,
            part,
            rec,
            gd,
            v_out,
            u64::from(data_len),
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_granule_ints(
    v: *const CGranuleView,
    col: i32,
    vals: *mut i64,
    nulls: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_granule_ints(
            i64::from(col),
            v.cast_mut().cast(),
            vals,
            nulls,
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_granule_f8(
    v: *const CGranuleView,
    col: i32,
    vals: *mut f64,
    nulls: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_granule_f8(
            i64::from(col),
            v.cast_mut().cast(),
            vals,
            nulls,
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_granule_strs(
    v: *const CGranuleView,
    col: i32,
    out: *mut CSiftStrCell,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_granule_strs(
            i64::from(col),
            v.cast_mut().cast(),
            out.cast(),
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_granule_str_codes(
    v: *const CGranuleView,
    col: i32,
    codes: *mut u32,
    nulls: *mut bool,
    gd_out: *mut CSiftGranuleDict,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_u1: u64 = 0;
        unsafe {
            let st = crate::scope::store::pg::storage::sift_f2s_pg_granule_str_codes(
                i64::from(col),
                v.cast_mut().cast(),
                codes,
                nulls,
                gd_out.cast(),
                &raw mut a_u1,
                err,
            );
            *ok_out = a_u1 != 0;
            st
        }
    })
}
pub(crate) unsafe fn sift_pg_mem_read_strs(
    v: *const c_void,
    leaf: i32,
    at: *const u16,
    n: u32,
    cells: *mut CSiftStrCell,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        if at.is_null() {
            return unsafe { crate::status_of(err, sift_pg_granule_strs(v.cast(), leaf, cells)) };
        }
        unsafe {
            crate::scope::store::pg::storage::sift_f2s_pg_granule_point_strs(
                i64::from(leaf),
                v.cast_mut().cast(),
                at.cast_mut().cast(),
                cells.cast(),
                u64::from(n),
                err,
            )
        }
    })
}
unsafe fn granule_point_call(
    sub: u64,
    v: *const CGranuleView,
    leaf: i32,
    at: *const u16,
    n: u16,
    o: *mut c_void,
    nl: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        unsafe {
            {
                crate::check_status(match sub {
                    7 => crate::scope::store::pg::storage::sift_f2s_pg_granule_point_ints(
                        i64::from(leaf),
                        v.cast_mut().cast(),
                        at.cast_mut().cast(),
                        o.cast(),
                        nl,
                        u64::from(n),
                        err,
                    ),
                    8 => crate::scope::store::pg::storage::sift_f2s_pg_granule_point_f8(
                        i64::from(leaf),
                        v.cast_mut().cast(),
                        at.cast_mut().cast(),
                        o.cast(),
                        nl,
                        u64::from(n),
                        err,
                    ),
                    _ => unreachable!(),
                })
                .map(|()| ())
            }
        }
        .err()
        .unwrap_or(SiftStatus::Ok)
    })
}
pub(crate) unsafe fn sift_pg_w5a_granule_point_ints(
    v: *const CGranuleView,
    leaf: i32,
    at: *const u16,
    n: u16,
    o: *mut i64,
    nl: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { granule_point_call(7, v, leaf, at, n, o.cast(), nl) }
}
pub(crate) unsafe fn sift_pg_w5a_granule_point_f8(
    v: *const CGranuleView,
    leaf: i32,
    at: *const u16,
    n: u16,
    o: *mut f64,
    nl: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { granule_point_call(8, v, leaf, at, n, o.cast(), nl) }
}
pub(crate) unsafe fn sift_pg_w4_granule_tags(
    v: *const CGranuleView,
    phys: i32,
    tags: *mut u8,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_granule_tags(
            i64::from(phys),
            v.cast_mut().cast(),
            tags,
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_w5a_build_col_map(
    store: *const CF2Store,
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_p3 = core::ptr::null_mut();
        let st = unsafe {
            crate::scope::store::pg::storage::sift_f2s_pg_build_col_map(
                store.cast_mut().cast(),
                rel,
                part,
                &raw mut a_p3,
                err,
            )
        };
        *out = a_p3.cast();
        st
    })
}
pub(crate) unsafe fn sift_pg_w4_decode_keyp(
    v: *const CGranuleView,
    phys: i32,
    nr: u32,
    out: *mut *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        host_try_copy(err, || {
            *out = crate::host::sift_f2_decode_keyp(v.cast(), phys, nr as i32)
        })
    })
}
pub(crate) unsafe fn sift_pg_w4_path_granule_exact<E>(
    rel: *mut HostRel,
    part: *mut sift_abi::handles::SiftPart,
    gdir: *const c_void,
    exc: *const E,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            *ok_out =
                crate::host::sift_f2_path_granule_exact(rel, part.cast(), gdir.cast(), exc.cast())
        })
    })
}
pub(crate) unsafe fn sift_pg_w5a_tstride_build(
    time: *const i64,
    time_null: *const u8,
    n: u32,
    st_out: *mut CTimeStride,
    n_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            *n_out =
                crate::host::sift_tstride_build(opt_slice(time, n as usize), time_null, n, st_out)
                    as i32
        })
    })
}
pub(crate) unsafe fn sift_pg_preagg_part_open(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    out: &mut *const CPreaggCubesPrefix,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *out = ptr::null();
        host_try_copy(err, || {
            *out = crate::f2::preagg::api::engine_v2::sift_preagg_part_open(rel, part).cast()
        })
    })
}
pub(crate) unsafe fn sift_pg_w4_preagg_open<S>(
    st_p: *mut S,
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
    oid: u32,
    pred: *const c_void,
    map_group_leaf: i32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            *ok_out = crate::host::sift_preagg_stored_open(
                st_p.cast(),
                heap,
                base,
                oid,
                pred.cast(),
                map_group_leaf,
            )
        })
    })
}
pub(crate) unsafe fn sift_pg_w4_preagg_ensure_ledger<S>(
    st_p: *mut S,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            *ok_out = crate::host::sift_preagg_stored_ensure_ledger(st_p.cast())
        })
    })
}
pub(crate) unsafe fn sift_pg_w4_preagg_stored_part<S, R>(
    st_p: *mut S,
    d: *const CSiftPartDesc,
    out: &mut *const R,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            *out = crate::host::sift_preagg_stored_part(st_p.cast(), d.cast()).cast()
        })
    })
}
pub(crate) unsafe fn sift_pg_w4_preagg_gran_rec<S, R>(
    st_p: *mut S,
    part_gen: u64,
    g: u32,
    out: &mut *const R,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            let p = st_p.cast::<crate::shared::CSiftPreaggStored>();
            if !crate::host::sift_preagg_stored_ensure_ledger(p) {
                *out = ptr::null();
            } else if !(*p).cursor.is_null() {
                *out = crate::f2::preagg::derived_ledger_api::dir::sift_derived_cursor_find(
                    (*p).cursor.cast(),
                    (&raw const (*p).ledger),
                    part_gen,
                    g,
                    false,
                )
                .cast();
            } else {
                *out = crate::f2::preagg::derived_ledger_api::sift_derived_granule_record(
                    (&raw const (*p).ledger),
                    part_gen,
                    g,
                )
                .cast();
            }
        })
    })
}
pub(crate) unsafe fn sift_pg_w4_preagg_open_part_sec<P>(
    index: *mut HostRel,
    d: *const CSiftPartDesc,
    sec_tag: u16,
    ppart_out: &mut *mut sift_pg_col::host::types::CSiftPart,
    pp_out: &mut *mut P,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_u1: u64 = 0;
        crate::try_status!(unsafe {
            crate::scope::store::pg::storage::sift_f2s_pg_derived_part_id(
                index.cast(),
                &raw mut a_u1,
                err,
            )
        });
        let pid = a_u1 as u32;
        unsafe {
            host_try_copy(err, || {
                let ppart = crate::host::sift_part_open_desc(index, d.cast(), pid);
                *ppart_out = ppart;
                *pp_out = crate::f2::preagg::api::engine_v2::sift_preagg_part_open_section(
                    index, ppart, sec_tag,
                )
                .cast();
            })
        }
    })
}
pub(crate) unsafe fn sift_pg_w4_preagg_gran_read<P, G>(
    index: *mut HostRel,
    pp: *const P,
    cube: i32,
    g: u32,
    out: *mut G,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            crate::f2::preagg::api::engine_v2::sift_preagg_gran_read(
                index,
                pp.cast(),
                cube,
                g,
                out.cast(),
            );
        })
    })
}
/* ---- DV / Pending Deletes / L0 / KeyStore / KeyMap / CDict / Par ---- */
pub(crate) unsafe fn sift_pg_w5a_dv_read_stream(
    rel: *mut HostRel,
    d: *const CSiftPartDesc,
    part_id: u32,
    rows: *const u16,
    len_out: &mut u32,
    out: &mut *mut CScopeDv,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            *out = crate::host::sift_dv_read_stream(rel, d.cast(), part_id, rows, len_out).cast()
        })
    })
}
pub(crate) unsafe fn sift_pg_w5a_dv_visible_rows(
    dg: *const CScopeDvGran,
    snap: *mut sift_abi::HostSnap,
    out: *mut u16,
    cap: u32,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            *n_out = u32::from(crate::host::sift_dv_visible_rows(
                dg.cast(),
                snap,
                out,
                cap as u16,
            ))
        })
    })
}
pub(crate) unsafe fn sift_pg_w5a_dv_stamp(
    rel: *mut HostRel,
    blk: u32,
    out: *mut CChainStamp,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            let st = crate::host::sift_dv_stamp(rel, blk);
            ptr::copy_nonoverlapping(
                (&raw const st).cast::<u8>(),
                out.cast::<u8>(),
                core::mem::size_of::<CChainStamp>(),
            );
        })
    })
}
pub(crate) unsafe fn sift_pg_dv_refresh_dirty(
    base: *mut sift_abi::HostRel,
    pd: *mut CSiftPartDesc,
    ng: u32,
    dg_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *dg_out = 0;
        host_try_copy(err, || {
            let _ = crate::host::sift_dv_refresh_desc(base, pd.cast());
            if (*pd).dv_blk != crate::scope::store::INVALID_BLOCK_NUMBER {
                *dg_out = crate::host::sift_dv_dirty_granules(
                    base,
                    pd.cast(),
                    ptr::null_mut(),
                    ng,
                    ptr::null_mut(),
                );
            }
        })
    })
}
pub(crate) unsafe fn sift_pg_w6a_dv_stream_len(
    rel: *mut HostRel,
    dv_blk: u32,
    len_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        if dv_blk == crate::scope::store::INVALID_BLOCK_NUMBER {
            *len_out = 0;
            return SiftStatus::Ok;
        }
        host_try_copy(err, || {
            *len_out = crate::host::sift_dv_stream_len(rel, dv_blk)
        })
    })
}
pub(crate) unsafe fn sift_pg_w5a_pending_dead_head(
    rel: *mut HostRel,
    part_id: u64,
    head: u32,
    snap: *mut sift_abi::HostSnap,
    out: &mut *mut u64,
    n_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            *out = crate::host::sift_f2_pending_dead_head(rel, part_id, head, snap, n_out)
        })
    })
}
pub(crate) unsafe fn sift_pg_w5a_pdel_idx_chain(
    dead: *const u64,
    ndead: i32,
    out: &mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            *out = crate::host::sift_pdel_idx_chain(dead, ndead, ptr::null_mut()).cast()
        })
    })
}
pub(crate) unsafe fn sift_pg_w5b_pdel_idx_build(
    tids: *const u64,
    n: i32,
    out: &mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            *out = crate::host::sift_pdel_idx_build(tids, n).cast()
        })
    })
}
pub(crate) unsafe fn sift_pg_w5a_pend_del_stamp(
    rel: *mut HostRel,
    part_id: u64,
    head: u32,
    out: *mut CChainStamp,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            let st = crate::host::sift_pend_del_stamp(rel, part_id, head, 0);
            ptr::copy_nonoverlapping(
                (&raw const st).cast::<u8>(),
                out.cast::<u8>(),
                core::mem::size_of::<CChainStamp>(),
            );
        })
    })
}
