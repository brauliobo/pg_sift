use super::*;
use crate::seg::hooks::seg_direct_status;
#[inline]
pub unsafe fn cseg_point_stream_open_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    keys: *const i64,
    nkeys: c_int,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::points_stream::sift_rs_cseg_point_stream_open(
                    seg, col, keys, nkeys, out,
                )
            }),
        )
    }
}
#[inline]
pub unsafe fn cseg_point_stream_open_places_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    from: u32,
    to: u32,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::points_stream::sift_rs_cseg_point_stream_open_places(
                    seg, col, from, to, out,
                )
            }),
        )
    }
}
#[derive(Debug)]
pub struct CsegPointTidsTryArgs<'a0, 'a1, 'a2> {
    pub seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    pub col: c_int,
    pub keys: *const i64,
    pub nkeys: c_int,
    pub keep: *const u64,
    pub tids: &'a0 mut *mut u64,
    pub n: &'a1 mut u32,
    pub out: *mut bool,
    pub err: &'a2 mut SiftErrBuf,
}
#[inline]
pub unsafe fn cseg_point_tids_try(
    CsegPointTidsTryArgs {
        seg,
        col,
        keys,
        nkeys,
        keep,
        tids,
        n,
        out,
        err,
    }: CsegPointTidsTryArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::points::sift_rs_cseg_point_tids(
                    crate::seg::points::SiftRsCsegPointTidsArgs {
                        seg,
                        col,
                        keys,
                        nkeys,
                        keep,
                        tids,
                        ntids: n,
                        out,
                    },
                )
            }),
        )
    }
}
#[derive(Debug)]
pub struct CsegPointRowsTryArgs<'a0, 'a1, 'a2> {
    pub seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    pub col: c_int,
    pub keys: *const i64,
    pub nkeys: c_int,
    pub rows: &'a0 mut *mut u32,
    pub nrows: &'a1 mut u32,
    pub out: *mut bool,
    pub err: &'a2 mut SiftErrBuf,
}
#[inline]
pub unsafe fn cseg_point_rows_try(
    CsegPointRowsTryArgs {
        seg,
        col,
        keys,
        nkeys,
        rows,
        nrows,
        out,
        err,
    }: CsegPointRowsTryArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::points::sift_rs_cseg_point_rows(seg, col, keys, nkeys, rows, nrows, out)
            }),
        )
    }
}
#[derive(Debug)]
pub struct CsegDictPlacesTryArgs<'a0, 'a1, 'a2> {
    pub seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    pub col: c_int,
    pub op: c_int,
    pub val: *const SiftColValueC,
    pub from: &'a0 mut u32,
    pub to: &'a1 mut u32,
    pub out: *mut bool,
    pub err: &'a2 mut SiftErrBuf,
}
#[inline]
pub unsafe fn cseg_dict_places_try(
    CsegDictPlacesTryArgs {
        seg,
        col,
        op,
        val,
        from,
        to,
        out,
        err,
    }: CsegDictPlacesTryArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::dict_search_exports::sift_rs_cseg_dict_places(
                    seg, col, op, val, from, to, out,
                )
            }),
        )
    }
}
#[inline]
pub unsafe fn cseg_dict_codes_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    from: u32,
    to: u32,
    keys: *mut i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::points_stream::sift_rs_cseg_dict_codes(seg, col, from, to, keys)
            }),
        )
    }
}
#[derive(Debug)]
pub struct CsegGorderTidsGroupRangeTryArgs<'a0> {
    pub seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    pub col: c_int,
    pub lo: i64,
    pub hi: i64,
    pub limit: u32,
    pub tids: *mut *mut u64,
    pub n: *mut u32,
    pub out: *mut bool,
    pub err: &'a0 mut SiftErrBuf,
}
#[inline]
pub unsafe fn cseg_gorder_tids_group_range_try(
    CsegGorderTidsGroupRangeTryArgs {
        seg,
        col,
        lo,
        hi,
        limit,
        tids,
        n,
        out,
        err,
    }: CsegGorderTidsGroupRangeTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::gorder::exports::sift_rs_cseg_gorder_tids_group_range(
                    crate::seg::gorder::exports::SiftRsCsegGorderTidsGroupRangeArgs {
                        seg,
                        gcol: col,
                        lo,
                        hi,
                        limit,
                        tids,
                        ntids: n,
                        out,
                    },
                )
            }),
        )
    }
}
#[derive(Debug)]
pub struct CsegGorderTidsGroupTryArgs<'a0, 'a1, 'a2> {
    pub seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    pub col: c_int,
    pub gcol: c_int,
    pub group: i64,
    pub lo: i64,
    pub hi: i64,
    pub limit: u32,
    pub tids: &'a0 mut *mut u64,
    pub n: &'a1 mut u32,
    pub out: *mut bool,
    pub err: &'a2 mut SiftErrBuf,
}
#[inline]
pub unsafe fn cseg_gorder_tids_group_try(
    CsegGorderTidsGroupTryArgs {
        seg,
        col,
        gcol,
        group,
        lo,
        hi,
        limit,
        tids,
        n,
        out,
        err,
    }: CsegGorderTidsGroupTryArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::gorder::exports::sift_rs_cseg_gorder_tids_group(
                    crate::seg::gorder::exports::SiftRsCsegGorderTidsGroupArgs {
                        seg,
                        col,
                        gcol,
                        group,
                        lo,
                        hi,
                        limit,
                        tids,
                        ntids: n,
                        out,
                    },
                )
            }),
        )
    }
}
#[derive(Debug)]
pub struct CsegGorderTidsKeysTryArgs<'a0> {
    pub seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    pub col: c_int,
    pub set: *const i64,
    pub nset: u32,
    pub limit: u32,
    pub tids: *mut *mut u64,
    pub n: *mut u32,
    pub out: *mut bool,
    pub err: &'a0 mut SiftErrBuf,
}
#[inline]
pub unsafe fn cseg_gorder_tids_keys_try(
    CsegGorderTidsKeysTryArgs {
        seg,
        col,
        set,
        nset,
        limit,
        tids,
        n,
        out,
        err,
    }: CsegGorderTidsKeysTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::gorder::scan::sift_rs_cseg_gorder_tids_keys(
                    crate::seg::gorder::scan::SiftRsCsegGorderTidsKeysArgs {
                        seg,
                        col,
                        keys: set,
                        nkeys: nset,
                        limit,
                        tids,
                        ntids: n,
                        out,
                    },
                )
            }),
        )
    }
}
#[derive(Debug)]
pub struct CsegGorderTidsGroupsTryArgs<'a0> {
    pub seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    pub col: c_int,
    pub set: *const i64,
    pub nset: u32,
    pub limit: u32,
    pub tids: *mut *mut u64,
    pub n: *mut u32,
    pub out: *mut bool,
    pub err: &'a0 mut SiftErrBuf,
}
#[inline]
pub unsafe fn cseg_gorder_tids_groups_try(
    CsegGorderTidsGroupsTryArgs {
        seg,
        col,
        set,
        nset,
        limit,
        tids,
        n,
        out,
        err,
    }: CsegGorderTidsGroupsTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::gorder::exports::sift_rs_cseg_gorder_tids_groups(
                    seg,
                    col,
                    set,
                    nset,
                    limit,
                    tids,
                    crate::seg::gorder::exports::SiftRsCsegGorderTidsGroupsArgs { ntids: n, out },
                )
            }),
        )
    }
}
#[derive(Debug)]
pub struct CsegPruneFullTryArgs<'a1> {
    pub setcut: *mut u64,
    pub sets: bool,
    pub err: &'a1 mut SiftErrBuf,
}
impl<'a1> CsegPruneFullTryArgs<'a1> {
    #[inline(always)]
    pub fn new(setcut: *mut u64, sets: bool, err: &'a1 mut SiftErrBuf) -> Self {
        Self { setcut, sets, err }
    }
}

#[inline]
pub unsafe fn cseg_prune_full_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    t: &SiftCTestC,
    keep: *mut u64,
    ulo: u32,
    uhi: u32,
    CsegPruneFullTryArgs { setcut, sets, err }: CsegPruneFullTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::prune::sift_rs_cseg_prune(crate::seg::prune::SiftRsCsegPruneArgs {
                    seg,
                    col,
                    tr: t,
                    keep,
                    ulo,
                    uhi,
                    setcut,
                    sets,
                })
            }),
        )
    }
}
#[derive(Debug)]
pub struct CsegPruneSetsTryArgs<'a0, 'a1> {
    pub seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    pub col: c_int,
    pub t: &'a0 SiftCTestC,
    pub keep: *mut u64,
    pub ulo: u32,
    pub uhi: u32,
    pub setcut: *mut u64,
    pub err: &'a1 mut SiftErrBuf,
}
#[inline]
pub unsafe fn cseg_prune_sets_try(
    CsegPruneSetsTryArgs {
        seg,
        col,
        t,
        keep,
        ulo,
        uhi,
        setcut,
        err,
    }: CsegPruneSetsTryArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::sets_exports::sift_rs_cseg_prune_sets(
                    seg, col, t, keep, ulo, uhi, setcut,
                )
            }),
        )
    }
}
#[inline]
pub unsafe fn cseg_unit_fill_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
    off: u32,
    len: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::seg::core_exports::sift_rs_cseg_unit_fill(seg, u, off, len, err),
        )
    }
}
#[inline]
pub unsafe fn cseg_dict_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    out: &mut *mut SiftCDictC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::seg::dict_exports::sift_rs_cseg_dict(seg, col, out, err),
        )
    }
}
#[inline]
pub unsafe fn cseg_dict_search_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    op: c_int,
    out: &mut *mut SiftCDictC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::dict_search_exports::sift_rs_cseg_dict_search(seg, col, op, out)
            }),
        )
    }
}
