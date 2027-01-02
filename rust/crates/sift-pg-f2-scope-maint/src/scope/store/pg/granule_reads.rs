use crate::scope::store::cfg::structs::{CGranuleView, CPartDict, CPreaggCubesPrefix};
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
pub(crate) fn sift_pg_w5a_part_read_ranges<R>(
    rel: &HostRel,
    part: &mut sift_pg_col::host::types::CSiftPart,
    ranges: &[R],
    buf: &mut [u8],
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_part_read_ranges(
            ranges.len() as i64,
            rel.as_ptr(),
            part,
            ranges.as_ptr().cast(),
            buf.as_mut_ptr().cast(),
            err,
        )
    })
}
pub(crate) fn sift_pg_w5a_part_read_nonnull_rows(
    rel: &HostRel,
    part: &mut sift_pg_col::host::types::CSiftPart,
    gd: &CSiftGranuleDesc,
    phys: i32,
    out: &mut [u16],
    n_out: &mut u16,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut count = 0;
        let status = unsafe {
            crate::scope::store::pg::storage::sift_f2s_pg_part_read_nonnull_rows(
                i64::from(phys),
                rel.as_ptr(),
                part,
                ptr::from_ref(gd).cast(),
                out.as_mut_ptr(),
                out.len() as u64,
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
pub(crate) fn sift_pg_w5a_part_read_vers<V>(
    rel: Option<&HostRel>,
    part: &mut sift_pg_col::host::types::CSiftPart,
    dir: Option<&CSiftGranuleDesc>,
    g: u32,
    out: &mut *mut V,
) -> Result<(), sift_host::SiftError> {
    part_read_gran_ptr(crate::scope::store::pg::storage::sift_f2s_pg_part_read_vers, rel, part, dir, g, out)
}
fn part_read_gran_ptr<V, P, O>(
    f: unsafe extern "C" fn(
        *mut HostRel,
        *mut sift_pg_col::host::types::CSiftPart,
        *const P,
        u64,
        *mut *mut O,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    rel: Option<&HostRel>,
    part: &mut sift_pg_col::host::types::CSiftPart,
    dir: Option<&P>,
    g: u32,
    out: &mut *mut V,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut ptr_out: *mut O = core::ptr::null_mut();
        let st = unsafe {
            f(
                rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                part,
                dir.map_or(ptr::null(), ptr::from_ref),
                u64::from(g),
                &raw mut ptr_out,
                err,
            )
        };
        *out = ptr_out.cast();
        st
    })
}
pub(crate) fn sift_pg_w5a_part_read_tstride(
    rel: &HostRel,
    part: &mut sift_pg_col::host::types::CSiftPart,
    g: u32,
    out: &mut *mut CTimeStride,
) -> Result<i32, sift_host::SiftError> {
    let mut n = 0;
    (sift_pg_base::guard::call_host(|err| {
        let mut a_i0: i64 = 0;
        let mut a_p2 = core::ptr::null_mut();
        let st = unsafe {
            crate::scope::store::pg::storage::sift_f2s_pg_part_read_tstride(
                rel.as_ptr(),
                part,
                u64::from(g),
                &raw mut a_i0,
                &raw mut a_p2,
                err,
            )
        };

        *out = a_p2.cast();
        n = a_i0 as i32;

        st
    }))?;
    Ok(n)
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w6a_part_read_tids(rel: *mut HostRel, part: *mut sift_pg_col::host::types::CSiftPart, dir: *const c_void, g: u32, out: &mut *mut u64) -> Result<(), sift_host::SiftError> => part_read_gran_ptr(crate::scope::store::pg::storage::sift_f2s_pg_part_read_tids, rel.as_ref(), &mut *part, dir.cast::<CSiftGranuleDesc>().as_ref(), g, out,);
}
#[inline]
pub(crate) unsafe fn sift_pg_part_dict_load(
    rel: Option<&HostRel>,
    part: *mut sift_pg_col::host::types::CSiftPart,
    leaf: i32,
    out: &mut *const CPartDict,
) -> Result<(), sift_host::SiftError> {
    {
        sift_pg_base::guard::call_host(|err| {
            let mut a_p2 = core::ptr::null_mut();
            unsafe {
                let st = crate::scope::store::pg::storage::sift_f2s_pg_part_dict_load(
                    i64::from(leaf),
                    rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                    part,
                    &raw mut a_p2,
                    err,
                );
                *out = a_p2.cast();
                st
            }
        })
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w5a_tier_host_prime(rel: *mut HostRel, parts: *const *const CSiftPartDesc, n: i32) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { crate::scope::store::pg::storage::sift_f2s_pg_tier_host_prime(i64::from(n), rel, parts.cast(), err,) });
    pub(crate) sift_pg_w4_granule_open_part(rel: *mut HostRel, part: *mut sift_pg_col::host::types::CSiftPart, rec: *const c_char, data_len: u32, gd: *const CSiftGranuleDesc, v_out: *mut CGranuleView) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { crate::scope::store::pg::storage::sift_f2s_pg_granule_open_part(rel, part, rec, gd, v_out, u64::from(data_len), err,) });
    pub(crate) sift_pg_granule_ints(v: *const CGranuleView, col: i32, vals: *mut i64, nulls: *mut bool) -> Result<(), sift_host::SiftError> => crate::call_host_ptr(|err| unsafe { crate::scope::store::pg::storage::sift_f2s_pg_granule_ints(i64::from(col), v.cast(), vals, nulls, err,) });
    pub(crate) sift_pg_granule_f8(v: *const CGranuleView, col: i32, vals: *mut f64, nulls: *mut bool) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { crate::scope::store::pg::storage::sift_f2s_pg_granule_f8(i64::from(col), v.cast(), vals, nulls, err,) });
    pub(crate) sift_pg_granule_strs(v: *const CGranuleView, col: i32, out: *mut CSiftStrCell) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { crate::scope::store::pg::storage::sift_f2s_pg_granule_strs(i64::from(col), v.cast(), out.cast(), err,) });
}
pub(crate) unsafe fn sift_pg_granule_str_codes(
    v: *const CGranuleView,
    col: i32,
    codes: *mut u32,
    nulls: *mut bool,
    gd_out: *mut CSiftGranuleDict,
) -> Result<bool, sift_host::SiftError> {
    let mut ok = false;
    (sift_pg_base::guard::call_host(|err| {
        let mut a_u1: u64 = 0;
        unsafe {
            let st = crate::scope::store::pg::storage::sift_f2s_pg_granule_str_codes(
                i64::from(col),
                v.cast(),
                codes,
                nulls,
                gd_out.cast(),
                &raw mut a_u1,
                err,
            );
            ok = a_u1 != 0;
            st
        }
    }))?;
    Ok(ok)
}
pub(crate) fn sift_pg_mem_read_strs(
    v: &CGranuleView,
    leaf: i32,
    at: Option<&[u16]>,
    cells: &mut [CSiftStrCell],
) -> Result<(), sift_host::SiftError> {
    let Some(at) = at else {
        return unsafe { sift_pg_granule_strs(v, leaf, cells.as_mut_ptr()) };
    };
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_granule_point_strs(
            i64::from(leaf),
            ptr::from_ref(v).cast(),
            at.as_ptr().cast(),
            cells.as_mut_ptr().cast(),
            at.len() as u64,
            err,
        )
    })
}
fn granule_point_call(
    sub: u64,
    v: &CGranuleView,
    leaf: i32,
    at: &[u16],
    o: &mut c_void,
    nl: &mut [bool],
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        match sub {
            7 => crate::scope::store::pg::storage::sift_f2s_pg_granule_point_ints(
                i64::from(leaf),
                ptr::from_ref(v).cast(),
                at.as_ptr().cast(),
                ptr::from_mut(o).cast(),
                nl.as_mut_ptr(),
                at.len() as u64,
                err,
            ),
            8 => crate::scope::store::pg::storage::sift_f2s_pg_granule_point_f8(
                i64::from(leaf),
                ptr::from_ref(v).cast(),
                at.as_ptr().cast(),
                ptr::from_mut(o).cast(),
                nl.as_mut_ptr(),
                at.len() as u64,
                err,
            ),
            _ => SiftStatus::ErrInvalidParam,
        }
    })
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w5a_granule_point_ints(v: *const CGranuleView, leaf: i32, at: *const u16, n: u16, o: *mut i64, nl: *mut bool) -> Result<(), sift_host::SiftError> => granule_point_call(7, &*v, leaf, opt_slice(at, usize::from(n)), &mut *o.cast(), sift_pg_base::guard::opt_slice_mut(nl, usize::from(n)));
    pub(crate) sift_pg_w5a_granule_point_f8(v: *const CGranuleView, leaf: i32, at: *const u16, n: u16, o: *mut f64, nl: *mut bool) -> Result<(), sift_host::SiftError> => granule_point_call(8, &*v, leaf, opt_slice(at, usize::from(n)), &mut *o.cast(), sift_pg_base::guard::opt_slice_mut(nl, usize::from(n)));
    pub(crate) sift_pg_w4_granule_tags(v: *const CGranuleView, phys: i32, tags: *mut u8) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { crate::scope::store::pg::storage::sift_f2s_pg_granule_tags(i64::from(phys), v.cast(), tags, err,) });
}
#[inline]
pub(crate) fn sift_pg_w5a_build_col_map(
    store: &sift_pg_table::types::CSiftF2Store,
    rel: &HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
) -> Result<Option<core::ptr::NonNull<sift_pg_table::common::CSiftF2ColMap>>, sift_host::SiftError> {
    let mut map = core::ptr::null_mut();
    unsafe {
        sift_pg_base::guard::call_host(|err| {
            crate::scope::store::pg::storage::sift_f2s_pg_build_col_map(
                core::ptr::from_ref(store).cast(),
                rel.as_ptr(),
                core::ptr::from_ref(part).cast_mut(),
                &raw mut map,
                err,
            )
        })?;
    }
    Ok(core::ptr::NonNull::new(map.cast()))
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w4_decode_keyp(v: *const CGranuleView, phys: i32, nr: u32, out: *mut *mut bool) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *out = crate::host::sift_f2_decode_keyp(&*v.cast(), phys, nr as i32).as_mut_ptr() });
}
pub(crate) unsafe fn sift_pg_w4_path_granule_exact<E>(
    rel: &HostRel,
    part: *mut sift_abi::handles::SiftPart,
    gdir: *const c_void,
    exc: *const E,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let part = &*part.cast::<sift_pg_col::host::types::CSiftPart>();
            *ok_out = crate::host::sift_f2_path_granule_exact(
                rel,
                part,
                sift_pg_base::guard::opt_slice(gdir.cast(), part.hdr().ngranules as usize),
                &*exc.cast(),
            )
        })
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w5a_tstride_build(time: *const i64, time_null: *const u8, n: u32, st_out: *mut CTimeStride, n_out: &mut i32) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *n_out = crate::host::sift_tstride_build(opt_slice(time, n as usize),sift_pg_base::guard::some_slice(time_null,n as usize),sift_pg_base::guard::opt_slice_mut(st_out.cast(),crate::f2::consts::SIFT_GRANULE_STRIDES)) as i32 });
}
#[inline]
pub(crate) fn sift_pg_preagg_part_open(
    rel: &HostRel,
    part: &mut sift_pg_col::host::types::CSiftPart,
    out: &mut *const CPreaggCubesPrefix,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = ptr::null();
        crate::scope::store::pg::pg_try_copy(|| {
            *out = crate::f2::preagg::api::engine_v2::sift_preagg_part_open(rel.as_ptr(), part).cast()
        })
    }
}
pub(crate) fn sift_pg_w4_preagg_open<S>(
    st_p: &mut S,
    heap: Option<&HostRel>,
    base: Option<&sift_abi::HostRel>,
    oid: u32,
    pred: Option<&sift_abi::PgList>,
    map_group_leaf: i32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            *ok_out = crate::host::sift_preagg_stored_open(
                ptr::from_mut(st_p).cast(),
                heap.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                base.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                oid,
                pred.map_or(ptr::null(), |p| ptr::from_ref(p).cast()),
                map_group_leaf,
            )
        })
    }
}
pub(crate) fn sift_pg_w4_preagg_ensure_ledger<S>(st_p: &mut S, ok_out: &mut bool) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            *ok_out = crate::host::sift_preagg_stored_ensure_ledger(ptr::from_mut(st_p).cast())
        })
    }
}
pub(crate) fn sift_pg_w4_preagg_stored_part<S, R>(
    st_p: &mut S,
    d: &CSiftPartDesc,
    out: &mut *const R,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            *out = crate::host::sift_preagg_stored_part(ptr::from_mut(st_p).cast(), ptr::from_ref(d).cast()).cast()
        })
    }
}
pub(crate) fn sift_pg_w4_preagg_gran_rec<S, R>(
    st_p: &mut S,
    part_gen: u64,
    g: u32,
    out: &mut *const R,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let p = ptr::from_mut(st_p).cast::<crate::shared::CSiftPreaggStored>();
            if !crate::host::sift_preagg_stored_ensure_ledger(p) {
                *out = ptr::null();
            } else if !(*p).cursor.is_null() {
                let p_ref = &*p;
                *out = crate::f2::preagg::derived_ledger_api::dir::sift_derived_cursor_find(
                    p_ref.cursor.cast(),
                    &raw const p_ref.ledger,
                    part_gen,
                    g,
                    false,
                )
                .cast();
            } else {
                *out = crate::f2::preagg::derived_ledger_api::sift_derived_granule_record(&(*p).ledger, part_gen, g)
                    .cast();
            }
        })
    }
}
pub(crate) fn sift_pg_w4_preagg_open_part_sec<P>(
    index: Option<&HostRel>,
    d: &CSiftPartDesc,
    sec_tag: u16,
    ppart_out: &mut *mut sift_pg_col::host::types::CSiftPart,
    pp_out: &mut *mut P,
) -> Result<(), sift_host::SiftError> {
    let mut a_u1: u64 = 0;
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_derived_part_id(
            index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
            &raw mut a_u1,
            err,
        )
    })?;
    let pid = a_u1 as u32;
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let ppart = crate::host::sift_part_open_desc(
                index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                ptr::from_ref(d).cast(),
                pid,
            );
            *ppart_out = ppart;
            *pp_out = crate::f2::preagg::api::engine_v2::sift_preagg_part_open_section(index, ppart, sec_tag).cast();
        })
    }
}
pub(crate) fn sift_pg_w4_preagg_gran_read<P, G>(
    index: Option<&HostRel>,
    pp: &P,
    cube: i32,
    g: u32,
    out: &mut G,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::f2::preagg::api::engine_v2::sift_preagg_gran_read(
                index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                ptr::from_ref(pp).cast(),
                cube,
                g,
                ptr::from_mut(out).cast(),
            );
        })
    }
}
/* ---- DV / Pending Deletes / L0 / KeyStore / KeyMap / CDict / Par ---- */
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w5a_dv_read_stream(rel: *mut HostRel, d: *const CSiftPartDesc, part_id: u32, rows: *const u16, len_out: &mut u32, out: &mut *mut CScopeDv) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *out = crate::host::sift_dv_read_stream(&*rel,&*d.cast(),part_id,sift_pg_base::guard::opt_slice(rows,(*d).ngranules as usize),len_out).into_raw().cast() });
    pub(crate) sift_pg_w5a_dv_visible_rows(dg: *const CScopeDvGran, snap: *mut sift_abi::HostSnap, out: *mut u16, cap: u32, n_out: &mut u32) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *n_out = u32::from(crate::host::sift_dv_visible_rows(&*dg.cast(),snap.as_ref(),sift_pg_base::guard::opt_slice_mut(out.cast(),cap as usize))) });
}
#[inline]
pub(crate) fn sift_pg_w5a_dv_stamp(rel: &HostRel, blk: u32, out: &mut CChainStamp) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let st = crate::host::sift_dv_stamp(&*rel.as_ptr(), blk);
            sift_pg_base::guard::copy_opt(
                (&raw const st).cast::<u8>(),
                ptr::from_mut(out).cast::<u8>(),
                core::mem::size_of::<CChainStamp>(),
            );
        })
    }
}
pub(crate) fn sift_pg_dv_refresh_dirty(
    base: &sift_abi::HostRel,
    pd: &mut CSiftPartDesc,
    ng: u32,
    dg_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    *dg_out = 0;
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let pd_ptr = ptr::from_mut(pd);
            let _ = crate::host::sift_dv_refresh_desc(&*base.as_ptr(), &mut *pd_ptr.cast());
            if (*pd_ptr).dv_blk != crate::scope::store::INVALID_BLOCK_NUMBER {
                *dg_out = crate::host::sift_dv_dirty_granules(&*base.as_ptr(), &*pd_ptr.cast(), &[], ng, None);
            }
        })
    }
}
#[inline]
pub(crate) fn sift_pg_w6a_dv_stream_len(
    rel: &HostRel,
    dv_blk: u32,
    len_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    {
        sift_pg_base::guard::call_host(|err| unsafe {
            if dv_blk == crate::scope::store::INVALID_BLOCK_NUMBER {
                *len_out = 0;
                return SiftStatus::Ok;
            }
            host_try_copy(&mut *err, || *len_out = crate::host::sift_dv_stream_len(&*rel.as_ptr(), dv_blk))
        })
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w5a_pending_dead_head(rel: *mut HostRel, part_id: u64, head: u32, snap: *mut sift_abi::HostSnap, out: &mut *mut u64, n_out: &mut i32) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { let dead = crate::host::sift_f2_pending_dead_head(&*rel, part_id, head, snap.as_ref(), &*sift_pg_base::pg::mcxt_current());
        *n_out = dead.as_ref().map_or(0, |v| v.len() as i32);
        *out = dead.map_or(core::ptr::null_mut(), |v| v.into_raw().cast()) });
    pub(crate) sift_pg_w5a_pdel_idx_chain(dead: *const u64, ndead: i32, out: &mut *const c_void) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *out = crate::host::sift_pdel_idx_chain(sift_pg_base::guard::opt_slice(dead,ndead.max(0) as usize),None).map_or(core::ptr::null(), |px| core::ptr::from_ref(px).cast()) });
    pub(crate) sift_pg_w5b_pdel_idx_build(tids: *const u64, n: i32, out: &mut *const c_void) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *out = core::ptr::from_mut(crate::host::sift_pdel_idx_build(sift_pg_base::guard::opt_slice(tids,n.max(0) as usize)).leak()).cast() });
}
#[inline]
pub(crate) fn sift_pg_w5a_pend_del_stamp(
    rel: &HostRel,
    part_id: u64,
    head: u32,
    out: &mut CChainStamp,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let st = crate::host::sift_pend_del_stamp(rel, part_id, head, 0);
            sift_pg_base::guard::copy_opt(
                (&raw const st).cast::<u8>(),
                ptr::from_mut(out).cast::<u8>(),
                core::mem::size_of::<CChainStamp>(),
            );
        })
    }
}
