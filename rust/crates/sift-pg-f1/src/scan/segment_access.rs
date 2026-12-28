use super::*;
use crate::seg::hooks::seg_direct_status;
#[inline]
fn direct_out<T>(mut out: T, call: impl FnOnce(&mut T, &mut SiftErrBuf) -> SiftStatus) -> T {
    let _ = sift_pg_base::guard::call_host(|eb| call(&mut out, eb));
    out
}
#[inline]
pub unsafe fn cseg_dirty_any_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    from: u32,
    n: u32,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::seg::core_exports::sift_rs_cseg_dirty_any(seg, from, n, out, err),
        )
    }
}
#[inline]
pub unsafe fn cseg_unit_pagemask_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
    pm: *mut u64,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::pagg_super_exports::sift_rs_cseg_unit_pagemask(seg, u, pm, out)
            }),
        )
    }
}
#[inline]
pub unsafe fn cseg_unit_pagemasks_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    first: u32,
    n: u32,
    pm: *mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::pagg_super_exports::sift_rs_cseg_unit_pagemasks(seg, first, n, pm)
            }),
        )
    }
}
#[inline]
pub unsafe fn cseg_dict_count_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    op: c_int,
    c: *const SiftColValueC,
    rows: *mut u64,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::dict_search_exports::sift_rs_cseg_dict_count(seg, col, op, c, rows, out)
            }),
        )
    }
}
#[inline]
pub unsafe fn cseg_ktab_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    out: &mut *const SiftCHistDimC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::sets_exports::sift_rs_cseg_ktab(seg, col, out)
            }),
        )
    }
}
#[inline]
pub unsafe fn cseg_gorder_info_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    entries: *mut u32,
    values: *mut u32,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::gorder::core_exports::sift_rs_cseg_gorder(
                    seg, col, entries, values, out,
                )
            }),
        )
    }
}
#[inline]
pub unsafe fn cseg_dict_view_lazy_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    d: *mut SiftColDictC,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::dict_exports::sift_rs_cseg_dict_view_lazy(seg, col, d, out)
            }),
        )
    }
}
#[inline]
pub unsafe fn cseg_dict_get_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    code: u32,
    len: &mut u32,
    buf: *mut c_char,
    out: &mut *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::dict_exports::sift_rs_cseg_dict_get(seg, col, code, len, buf, out)
            }),
        )
    }
}
#[inline]
pub unsafe fn cseg_live_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
    bits: *mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || crate::seg::core::cseg_live_impl(seg, u, bits)),
        )
    }
}
#[derive(Debug)]
pub struct CsegGorderGroupAtTryArgs<'a0> {
    pub seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    pub slot: c_int,
    pub gi: u32,
    pub group: *mut i64,
    pub vs: *mut u32,
    pub ve: *mut u32,
    pub ns: *mut u32,
    pub ne: *mut u32,
    pub err: &'a0 mut SiftErrBuf,
}
#[inline]
pub unsafe fn cseg_gorder_group_at_try(
    CsegGorderGroupAtTryArgs {
        seg,
        slot,
        gi,
        group,
        vs,
        ve,
        ns,
        ne,
        err,
    }: CsegGorderGroupAtTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::gorder::core_exports::sift_rs_cseg_gorder_group_at(
                    crate::seg::gorder::core_exports::SiftRsCsegGorderGroupAtArgs {
                        seg,
                        col: slot,
                        gi,
                        group,
                        vs,
                        ve,
                        ns,
                        ne,
                    },
                )
            }),
        )
    }
}
#[derive(Debug)]
pub struct CsegGorderEndsTryArgs<'a0, 'a1, 'a2, 'a3> {
    pub seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    pub slot: c_int,
    pub entries: *mut u32,
    pub values: *mut u32,
    pub head: &'a0 mut u32,
    pub vtotal: &'a1 mut u32,
    pub out: &'a2 mut bool,
    pub err: &'a3 mut SiftErrBuf,
}
#[inline]
pub unsafe fn cseg_gorder_ends_try(
    CsegGorderEndsTryArgs {
        seg,
        slot,
        entries,
        values,
        head,
        vtotal,
        out,
        err,
    }: CsegGorderEndsTryArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::gorder::core_exports::sift_rs_cseg_gorder_ends(
                    seg, slot, entries, values, head, vtotal, out,
                )
            }),
        )
    }
}
#[derive(Debug)]
pub struct CsegGorderRangeTryArgs<'a0> {
    pub seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    pub slot: c_int,
    pub gval: i64,
    pub vs: *mut u32,
    pub ve: *mut u32,
    pub ns: *mut u32,
    pub ne: *mut u32,
    pub err: &'a0 mut SiftErrBuf,
}
#[inline]
pub unsafe fn cseg_gorder_range_try(
    CsegGorderRangeTryArgs {
        seg,
        slot,
        gval,
        vs,
        ve,
        ns,
        ne,
        err,
    }: CsegGorderRangeTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::gorder::core_exports::sift_rs_cseg_gorder_range(
                    seg, slot, gval, vs, ve, ns, ne,
                )
            }),
        )
    }
}
#[derive(Debug)]
pub struct CsegGorderSeekTryArgs<'a0, 'a1> {
    pub seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    pub slot: c_int,
    pub vs: u32,
    pub ve: u32,
    pub key: i64,
    pub after: bool,
    pub keep: *mut c_void,
    pub out: &'a0 mut u32,
    pub err: &'a1 mut SiftErrBuf,
}
#[inline]
pub unsafe fn cseg_gorder_seek_try(
    CsegGorderSeekTryArgs {
        seg,
        slot,
        vs,
        ve,
        key,
        after,
        keep,
        out,
        err,
    }: CsegGorderSeekTryArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::gorder::scan::sift_rs_cseg_gorder_seek(
                    crate::seg::gorder::scan::SiftRsCsegGorderSeekArgs {
                        seg,
                        col: slot,
                        vs,
                        ve,
                        key,
                        after,
                        keep: keep.cast(),
                        out,
                    },
                )
            }),
        )
    }
}
#[derive(Debug)]
pub struct CsegGorderBeforeTryArgs<'a0, 'a1, 'a2, 'a3> {
    pub seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    pub slot: c_int,
    pub vs: u32,
    pub ve: u32,
    pub v: i64,
    pub desc: bool,
    pub clo: &'a0 mut u32,
    pub chi: &'a1 mut u32,
    pub memo: *mut c_void,
    pub out: &'a2 mut bool,
    pub err: &'a3 mut SiftErrBuf,
}
#[inline]
pub unsafe fn cseg_gorder_before_try(
    CsegGorderBeforeTryArgs {
        seg,
        slot,
        vs,
        ve,
        v,
        desc,
        clo,
        chi,
        memo,
        out,
        err,
    }: CsegGorderBeforeTryArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::gorder::scan::sift_rs_cseg_gorder_before(
                    crate::seg::gorder::scan::SiftRsCsegGorderBeforeArgs {
                        seg,
                        col: slot,
                        vs,
                        ve,
                        v,
                        desc,
                        clo,
                        chi,
                        memo: memo.cast(),
                        out,
                    },
                )
            }),
        )
    }
}
#[inline]
pub unsafe fn cseg_gorder_fill_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    slot: c_int,
    p: u32,
    w: u32,
    buf: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::gorder::core_exports::sift_rs_cseg_gorder_fill(
                    seg,
                    slot,
                    p,
                    w,
                    buf.cast(),
                )
            }),
        )
    }
}
#[inline]
pub unsafe fn cseg_gorder_str_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    slot: c_int,
    key: u32,
    len: &mut u32,
    out: &mut *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::gorder::exports::sift_rs_cseg_gorder_str(seg, slot, key, len, out)
            }),
        )
    }
}
#[inline]
pub unsafe fn cseg_gorder_strrank_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    slot: c_int,
    s: *const c_char,
    len: u32,
    after: bool,
    out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::gorder::exports::sift_rs_cseg_gorder_strrank(
                    seg, slot, s, len, after, out,
                )
            }),
        )
    }
}
#[inline]
pub unsafe fn cseg_unit_view_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
    v: &mut SiftCUnitViewC,
    out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::seg::core_exports::sift_rs_cseg_unit_view(seg, u, v, out, err),
        )
    }
}
#[inline]
pub unsafe fn cseg_live_rows_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    out: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::core_exports::sift_rs_cseg_live_rows(seg, out)
            }),
        )
    }
}
#[inline]
pub unsafe fn cseg_dirty_units_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    dirty: *mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::core_exports::sift_rs_cseg_dirty_units(seg, dirty)
            }),
        )
    }
}
#[derive(Debug)]
pub struct CsegUnitDeadTryArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    pub u: u32,
    pub cx: *mut HostMemCtx,
    pub dead: &'a0 mut *mut u64,
    pub ndead: &'a1 mut u32,
    pub room: &'a2 mut u32,
    pub out: &'a3 mut bool,
    pub err: &'a4 mut SiftErrBuf,
}
#[inline]
pub unsafe fn cseg_unit_dead_try(
    CsegUnitDeadTryArgs {
        seg,
        u,
        cx,
        dead,
        ndead,
        room,
        out,
        err,
    }: CsegUnitDeadTryArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::dead::sift_rs_cseg_unit_dead(seg, u, cx, dead, ndead, room, out)
            }),
        )
    }
}
#[inline]
pub unsafe fn cseg_point_is_tid(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
) -> bool {
    direct_out(false, |out, eb| unsafe {
        crate::guard::run_ffi(eb, || {
            crate::seg::points::sift_rs_cseg_point_is_tid(seg.cast_mut(), col, out)
        })
    })
}
#[inline]
pub unsafe fn cseg_point_count(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
) -> u32 {
    direct_out(0, |out, eb| unsafe {
        crate::seg::points_stream::sift_rs_cseg_point_count(seg.cast_mut(), col, out, eb)
    })
}
#[inline]
pub unsafe fn cseg_point_nkeys(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
) -> u32 {
    direct_out(0, |out, eb| unsafe {
        crate::seg::points_stream::sift_rs_cseg_point_nkeys(seg.cast_mut(), col, out, eb)
    })
}
#[inline]
pub unsafe fn cseg_gorder_grouped_by(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    gcol: c_int,
) -> bool {
    direct_out(false, |out, eb| unsafe {
        crate::guard::run_ffi(eb, || {
            crate::seg::gorder::exports::sift_rs_cseg_gorder_grouped_by(seg, col, gcol, out)
        })
    })
}
#[inline]
pub unsafe fn cseg_set_kinds(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
) -> u32 {
    direct_out(0, |out, eb| unsafe {
        crate::guard::run_ffi(eb, || {
            crate::seg::sets_exports::sift_rs_cseg_set_kinds(seg.cast_mut(), col, out)
        })
    })
}
#[inline]
pub unsafe fn cseg_dict_counted(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
) -> bool {
    direct_out(false, |out, eb| unsafe {
        crate::guard::run_ffi(eb, || {
            crate::seg::dict_exports::sift_rs_cseg_dict_counted(seg, col, out)
        })
    })
}
#[inline]
pub unsafe fn cseg_gorder_group(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    slot: c_int,
) -> c_int {
    direct_out(-1, |out, eb| unsafe {
        crate::guard::run_ffi(eb, || {
            crate::seg::gorder::core_exports::sift_rs_cseg_gorder_group(seg, slot, out)
        })
    })
}
#[inline]
pub unsafe fn cseg_super_fan(seg: *const sift_pg_col::host::types::SiftColSegmentC) -> u32 {
    direct_out(0, |out, eb| unsafe {
        crate::seg::pagg_super_exports::sift_rs_cseg_super_fan(seg.cast_mut(), out, eb)
    })
}
#[inline]
pub unsafe fn cseg_super_at(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
    skip: u32,
    k: &mut u32,
) -> bool {
    direct_out(false, |out, eb| unsafe {
        crate::guard::run_ffi(eb, || {
            crate::seg::pagg_super_exports::sift_rs_cseg_super_at(seg.cast_mut(), u, skip, k, out)
        })
    })
}
#[inline]
pub unsafe fn cseg_super_range(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    k: u32,
    first: &mut u32,
    n: &mut u32,
) {
    let mut eb = SiftErrBuf::uninit_header();
    let _ = unsafe {
        crate::guard::run_ffi(eb.as_mut_ptr(), || {
            crate::seg::pagg_super_exports::sift_rs_cseg_super_range(seg.cast_mut(), k, first, n)
        })
    };
}
#[inline]
pub unsafe fn cseg_super_of(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
    nsu: u32,
    k: &mut u32,
) -> bool {
    direct_out(false, |out, eb| unsafe {
        crate::guard::run_ffi(eb, || {
            crate::seg::pagg_super_exports::sift_rs_cseg_super_of(seg.cast_mut(), u, nsu, k, out)
        })
    })
}
#[inline]
pub unsafe fn cseg_dict_lazy(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    m: u32,
) -> bool {
    direct_out(false, |out, eb| unsafe {
        crate::guard::run_ffi(eb, || {
            crate::seg::dict_exports::sift_rs_cseg_dict_lazy(seg, col, m, out)
        })
    })
}
#[inline]
pub unsafe fn cseg_dict_inplace(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
) -> bool {
    direct_out(false, |out, eb| unsafe {
        crate::guard::run_ffi(eb, || {
            crate::seg::vers_live::sift_rs_cseg_dict_inplace(seg, col, out)
        })
    })
}
#[inline]
pub unsafe fn cseg_gorder_has(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
) -> bool {
    direct_out(false, |out, eb| unsafe {
        crate::guard::run_ffi(eb, || {
            crate::seg::gorder::exports::sift_rs_cseg_gorder_has(seg, col, out)
        })
    })
}
#[inline]
pub unsafe fn cseg_gorder_slot(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    grouped: bool,
) -> c_int {
    direct_out(-1, |out, eb| unsafe {
        crate::guard::run_ffi(eb, || {
            crate::seg::gorder::core_exports::sift_rs_cseg_gorder_slot(seg, col, grouped, out)
        })
    })
}
#[inline]
pub unsafe fn cseg_gorder_ngroups(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    slot: c_int,
) -> u32 {
    direct_out(0, |out, eb| unsafe {
        crate::guard::run_ffi(eb, || {
            crate::seg::gorder::core_exports::sift_rs_cseg_gorder_ngroups(seg, slot, out)
        })
    })
}
#[inline]
pub unsafe fn cseg_gorder_collation(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    slot: c_int,
) -> u32 {
    direct_out(0, |out, eb| unsafe {
        crate::guard::run_ffi(eb, || {
            crate::seg::gorder::exports::sift_rs_cseg_gorder_collation(seg, slot, out)
        })
    })
}
#[inline]
pub unsafe fn cseg_gorder_compact(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    slot: c_int,
) -> bool {
    direct_out(false, |out, eb| unsafe {
        crate::guard::run_ffi(eb, || {
            crate::seg::gorder::core_exports::sift_rs_cseg_gorder_compact(seg, slot, out)
        })
    })
}
#[inline]
pub unsafe fn cseg_dead_fits(seg: *mut sift_pg_col::host::types::SiftColSegmentC) -> bool {
    let (mut out, mut eb) = (false, SiftErrBuf::uninit_header());
    let _ = unsafe { crate::seg::dead::sift_rs_cseg_dead_fits(seg, &mut out, eb.as_mut_ptr()) };
    out
}
