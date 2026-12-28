use crate::abi::ws::{
    allocset_create, sift_r3_mcxt_delete, sift_r3_mcxt_reset, sift_r3_mcxt_switch,
};
use crate::amscan::core::unordered_batch_impl;
use crate::amscan::ord_merge::{
    ordm_next_impl, ordm_open_from_impl, ordm_state_impl, sift_ordm_compact, sift_ordm_ends,
    sift_ordm_group, sift_ordm_repeated,
};
use crate::amscan::{
    ColScanOpaqueC, SIFT_GORD_CHECK, SIFT_GORD_DEAD, SIFT_GORD_UNKNOWN, SiftOrdBoundC,
    SiftOrdMergeC, key_to_tid_d, ord_check_open_pg_try, ord_fill_pg, ord_heap_key_pg_try,
    ord_index_rel, ord_open_heap_first_pg_try, ord_pair_key_pg_try, ord_snapshot,
    ord_sort_begin_pg_try, ord_sort_end_pg, ord_sort_next_pg_try, ord_sort_perform_pg_try,
    ord_sort_put_pg_try, ord_spill_visit, ord_tuples_pg_try, ord_want_itup, ord_work_mem_kb,
    tid_to_key_d,
};
use crate::c::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_read_exact,
    sift_host_buffile_seek, sift_host_buffile_write,
};
use crate::scan::ggroups_gfree::{
    SiftColGroupsC, sift_rs_col_gorder_groups_next, sift_rs_col_gorder_groups_open,
};
use crate::scan::source::{sift_col_counters, sift_rs_col_close, sift_rs_col_open};
use crate::scan::{
    GOrdPairC, SIFT_COLO_NOACL, SIFT_COLO_POINT_ROWS, SIFT_COLO_POINTS, alloc_zero_in_try,
    bit_test, check_status, pfree_try,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::{sift_host_alloc_huge, sift_host_realloc_huge};
const ORD_ROWS: c_int = 1 << 28;
#[repr(C)]
#[derive(Copy, Clone, Eq, PartialEq)]
struct OrdRow {
    g: i64,
    k: i64,
    tid: u64,
    knull: bool,
}
impl Ord for OrdRow {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.g
            .cmp(&other.g)
            .then_with(|| self.knull.cmp(&other.knull))
            .then_with(|| self.k.cmp(&other.k))
            .then_with(|| self.tid.cmp(&other.tid))
    }
}
impl PartialOrd for OrdRow {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
#[repr(C)]
#[derive(Copy, Clone)]
struct OrdMark {
    g: i64,
    key: i64,
    isnull: bool,
    tid: CItemPointerData,
}
#[repr(C)]
struct ColOrd {
    cxt: *mut HostMemCtx,
    src: *mut crate::abi::src::SiftColSourceC,
    g: *mut SiftOrdMergeC,
    desc: bool,
    pairs: *mut GOrdPairC,
    npairs: u32,
    pcap: u32,
    nulls: *mut u64,
    nnulls: u32,
    ncap: u32,
    sort: *mut sift_abi::handles::Tuplesortstate,
    sput: *mut sift_abi::HostSlot,
    sget: *mut sift_abi::HostSlot,
    run: c_int,
    nullrun: bool,
    left: u32,
    idx: i64,
    step: c_int,
    ktup: *mut c_void,
    ntup: *mut c_void,
    koff: usize,
    otype: u32,
    ahead: bool,
    a_key: i64,
    a_null: bool,
    a_tid: CItemPointerData,
    a_st: c_int,
    mark: *mut OrdMark,
    nmark: u32,
    cmark: u32,
    mfile: *mut sift_abi::HostBufFile,
    mbase: u64,
    replay: u32,
    marked: bool,
    pair: bool,
    gtype: u32,
    goff: usize,
    goffn: usize,
    gleaf: c_int,
    kleaf: c_int,
    gcur: i64,
    gcursor: *mut SiftColGroupsC,
    bygroup: bool,
    gcxt: [*mut HostMemCtx; 2],
    gsel: usize,
    rows: *mut OrdRow,
    nrows: u32,
    rcap: u32,
    bad: bool,
}
#[inline]
fn ord_budget() -> usize {
    ord_work_mem_kb().saturating_mul(1024).min(4usize << 30)
}
#[inline]
fn ord_held(o: &ColOrd) -> usize {
    o.pcap as usize * size_of::<GOrdPairC>()
        + o.ncap as usize * size_of::<u64>()
        + o.rcap as usize * size_of::<OrdRow>()
}
unsafe fn ord_spill(o: *mut ColOrd, err: &mut SiftErrBuf) -> Result<(), SiftStatus> {
    unsafe {
        ord_spill_visit();
        let mem_kb = ord_work_mem_kb().saturating_sub(ord_held(&*o) / 1024);
        check_status(ord_sort_begin_pg_try(
            crate::amscan::pg::OrdSortBeginPgTryArgs {
                cxt: (*o).cxt,
                desc: (*o).desc,
                pair: (*o).pair,
                mem_kb,
                sort_out: &mut (*o).sort,
                sput_out: &mut (*o).sput,
                sget_out: &mut (*o).sget,
                err,
            },
        ))?;
        for r in 0..(*o).npairs as usize {
            let p = *(*o).pairs.add(r);
            check_status(ord_sort_put_pg_try(
                (*o).sort,
                (*o).sput,
                0,
                p.key,
                false,
                p.tid,
                err,
            ))?;
        }
        for r in 0..(*o).nnulls as usize {
            check_status(ord_sort_put_pg_try(
                (*o).sort,
                (*o).sput,
                0,
                0,
                true,
                *(*o).nulls.add(r),
                err,
            ))?;
        }
        for r in 0..(*o).nrows as usize {
            let row = *(*o).rows.add(r);
            check_status(ord_sort_put_pg_try(
                (*o).sort,
                (*o).sput,
                row.g,
                row.k,
                row.knull,
                row.tid,
                err,
            ))?;
        }
        if !(*o).pairs.is_null() {
            let _ = pfree_try(((*o).pairs as *mut u8).cast(), err);
        }
        if !(*o).nulls.is_null() {
            let _ = pfree_try(((*o).nulls as *mut u8).cast(), err);
        }
        if !(*o).rows.is_null() {
            let _ = pfree_try(((*o).rows as *mut u8).cast(), err);
        }
        (*o).pairs = ptr::null_mut();
        (*o).nulls = ptr::null_mut();
        (*o).rows = ptr::null_mut();
        (*o).npairs = 0;
        (*o).nnulls = 0;
        (*o).nrows = 0;
        (*o).pcap = 0;
        (*o).ncap = 0;
        (*o).rcap = 0;
        Ok(())
    }
}
unsafe fn ord_room(
    o: *mut ColOrd,
    arr: *mut *mut c_void,
    cap: &mut u32,
    esize: usize,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let ncap = (*cap * 2).max(1024);
        let budget = ord_budget();
        let limit = (budget / 2).min(budget.saturating_sub(64 * 1024));
        if ord_held(&*o) + (ncap - *cap) as usize * esize > limit {
            ord_spill(o, err)?;
            return Ok(false);
        }
        let bytes = ncap as usize * esize;
        let np = if (*arr).is_null() {
            sift_host_alloc_huge((*o).cxt, bytes, 0, false, err)
        } else {
            sift_host_realloc_huge((*arr).cast(), bytes, err)
        };
        if np.is_null() {
            return Err(SiftStatus::ErrOom);
        }
        *arr = np.cast();
        *cap = ncap;
        Ok(true)
    }
}
unsafe fn ord_add(
    o: *mut ColOrd,
    g: i64,
    k: i64,
    knull: bool,
    tid: u64,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe fn ord_push<T>(
        o: *mut ColOrd,
        arr: *mut *mut T,
        len: *mut u32,
        cap: *mut u32,
        val: T,
        err: &mut SiftErrBuf,
    ) -> Result<bool, SiftStatus> {
        unsafe {
            if *len < *cap
                || ord_room(o, arr.cast::<*mut c_void>(), &mut *cap, size_of::<T>(), err)?
            {
                *(*arr).add(*len as usize) = val;
                *len += 1;
                return Ok(true);
            }
            Ok(false)
        }
    }
    unsafe {
        if (*o).sort.is_null() {
            let pushed = if (*o).pair {
                ord_push(
                    o,
                    &mut (*o).rows,
                    &mut (*o).nrows,
                    &mut (*o).rcap,
                    OrdRow { g, k, tid, knull },
                    err,
                )?
            } else if knull {
                ord_push(
                    o,
                    &mut (*o).nulls,
                    &mut (*o).nnulls,
                    &mut (*o).ncap,
                    tid,
                    err,
                )?
            } else {
                ord_push(
                    o,
                    &mut (*o).pairs,
                    &mut (*o).npairs,
                    &mut (*o).pcap,
                    GOrdPairC { key: k, tid },
                    err,
                )?
            };
            if pushed {
                return Ok(());
            }
        }
        check_status(ord_sort_put_pg_try(
            (*o).sort,
            (*o).sput,
            g,
            k,
            knull,
            tid,
            err,
        ))
    }
}
unsafe fn ord_sort(
    scan: *mut sift_abi::HostIndexScan,
    o: *mut ColOrd,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let (mut n, mut tids, mut vals, mut isnull) = (0u32, ptr::null(), ptr::null(), ptr::null());
        let (mut vals2, mut isnull2) = (ptr::null(), ptr::null());
        while unordered_batch_impl(crate::amscan::core::UnorderedBatchImplArgs {
            scan: scan,
            n: &mut n,
            tids: &mut tids,
            vals: &mut vals,
            nulls: &mut isnull,
            vals2: if (*o).pair {
                &mut vals2
            } else {
                ptr::null_mut()
            },
            nulls2: if (*o).pair {
                &mut isnull2
            } else {
                ptr::null_mut()
            },
            err: err,
        })? {
            for r in 0..n {
                let tid = tid_to_key_d(&*tids.add(r as usize));
                if (*o).pair {
                    let kn = !isnull2.is_null() && bit_test(isnull2, r);
                    ord_add(
                        o,
                        *vals.add(r as usize),
                        *vals2.add(r as usize),
                        kn,
                        tid,
                        err,
                    )?;
                } else {
                    let kn = !isnull.is_null() && bit_test(isnull, r);
                    ord_add(o, 0, *vals.add(r as usize), kn, tid, err)?;
                }
            }
        }
        if !(*o).sort.is_null() {
            check_status(ord_sort_perform_pg_try((*o).sort, err))?;
        } else if (*o).pair {
            if (*o).nrows > 1 {
                sift_host::sort::sort_unstable(sift_pg_base::guard::opt_slice_mut(
                    (*o).rows,
                    (*o).nrows as usize,
                ));
            }
            (*o).left = (*o).nrows;
            (*o).idx = if (*o).desc { (*o).nrows as i64 - 1 } else { 0 };
        } else if (*o).npairs > 1 {
            sift_host::sort::sort_unstable(sift_pg_base::guard::opt_slice_mut(
                (*o).pairs,
                (*o).npairs as usize,
            ));
        }
        (*o).step = if (*o).desc { -1 } else { 1 };
        Ok(())
    }
}
unsafe fn ord_next_group(o: *mut ColOrd, err: &mut SiftErrBuf) -> Result<bool, SiftStatus> {
    unsafe {
        let prev = (*o).g;
        (*o).g = ptr::null_mut();
        (*o).ahead = false;
        let mut ok_grp = false;
        if !(*o).gcursor.is_null() {
            check_status(sift_rs_col_gorder_groups_next(
                (*o).gcursor,
                &mut (*o).gcur,
                &mut ok_grp,
                err,
            ))?;
        }
        if !ok_grp {
            sift_r3_mcxt_reset((*o).gcxt[(*o).gsel]);
            return Ok(false);
        }
        let mut b = core::mem::zeroed::<SiftOrdBoundC>();
        b.npin = 1;
        b.pinleaf[0] = (*o).gleaf;
        b.pinval[0] = (*o).gcur;
        (*o).gsel ^= 1;
        (*o).g = ordm_open_from_impl(crate::amscan::ord_merge::OrdmOpenFromImplArgs {
            prev,
            src: (*o).src,
            leaf: (*o).kleaf,
            rows: ORD_ROWS,
            desc: (*o).desc,
            nulls_first: (*o).desc,
            collid: 0,
            b: &b,
            cxt: (*o).gcxt[(*o).gsel],
            err,
        })?;
        sift_r3_mcxt_reset((*o).gcxt[(*o).gsel ^ 1]);
        if (*o).g.is_null()
            || sift_ordm_group(&*(*o).g) != (*o).gleaf
            || sift_ordm_ends(&*(*o).g)
            || sift_ordm_compact((*o).g)
        {
            (*o).bad = true;
            (*o).g = ptr::null_mut();
            return Ok(false);
        }
        Ok(true)
    }
}
unsafe fn ord_pair_open(
    scan: *mut sift_abi::HostIndexScan,
    so: &mut ColScanOpaqueC,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let o = so.ord as *mut ColOrd;
        check_status(allocset_create(
            (*o).cxt,
            c"sift_col ordered groups".as_ptr(),
            &mut (*o).gcxt[0],
            err,
        ))?;
        check_status(allocset_create(
            (*o).cxt,
            c"sift_col ordered groups".as_ptr(),
            &mut (*o).gcxt[1],
            err,
        ))?;
        let (mut has_key, mut is_null, mut only) = (false, false, 0i64);
        check_status(ord_pair_key_pg_try(
            scan,
            (*o).gtype,
            &mut has_key,
            &mut is_null,
            &mut only,
            err,
        ))?;
        if has_key && is_null {
            (*o).bygroup = true;
            return Ok(());
        }
        let onlyp = if has_key {
            &only as *const i64
        } else {
            ptr::null()
        };
        check_status(sift_rs_col_gorder_groups_open(
            crate::scan::ggroups_gfree::SiftRsColGorderGroupsOpenArgs {
                src: (*o).src,
                gcol: (*o).gleaf,
                kcol: (*o).kleaf,
                only: onlyp,
                desc: (*o).desc,
                cxt: (*o).cxt,
                out: &mut (*o).gcursor,
                err,
            },
        ))?;
        if !(*o).gcursor.is_null() {
            (*o).bygroup = true;
            let _ = ord_next_group(o, err)?;
            if !(*o).bad {
                return Ok(());
            }
            (*o).gcursor = ptr::null_mut();
            (*o).bygroup = false;
            (*o).bad = false;
        }
        ord_sort(scan, o, err)
    }
}
unsafe fn ord_open(
    scan: *mut sift_abi::HostIndexScan,
    so: *mut ColScanOpaqueC,
    desc: bool,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        check_status(ord_open_heap_first_pg_try(scan, so, err))?;
        let mut op = ptr::null_mut();
        check_status(alloc_zero_in_try(
            (*so).cxt,
            size_of::<ColOrd>(),
            &mut op,
            err,
        ))?;
        let o = op as *mut ColOrd;
        check_status(allocset_create(
            (*so).cxt,
            c"sift_col ordered scan".as_ptr(),
            &mut (*o).cxt,
            err,
        ))?;
        (*o).desc = desc;
        (*o).pair = (*so).ordpair;
        let old = sift_r3_mcxt_switch((*o).cxt);
        let body = (|| -> Result<(), SiftStatus> {
            check_status(ord_tuples_pg_try(crate::amscan::pg::OrdTuplesPgTryArgs {
                scan,
                pair: (*o).pair,
                out_type: &mut (*o).otype,
                out_gtype: &mut (*o).gtype,
                out_ktup: &mut (*o).ktup,
                out_ntup: &mut (*o).ntup,
                out_koff: &mut (*o).koff,
                out_goff: &mut (*o).goff,
                out_goffn: &mut (*o).goffn,
                err,
            }))?;
            check_status(sift_rs_col_open(
                crate::scan::source::ops::SiftRsColOpenArgs {
                    heap: (*so).heap,
                    index: ord_index_rel(scan).cast(),
                    snapshot: ord_snapshot(scan),
                    mcxt: (*o).cxt,
                    flags: SIFT_COLO_NOACL | SIFT_COLO_POINTS | SIFT_COLO_POINT_ROWS,
                    view: ptr::null(),
                    keys: ptr::null(),
                    out: (&raw mut (*o).src).cast(),
                    err,
                },
            ))?;
            (*so).ord = (o as *mut u8).cast();
            if (*o).pair {
                (*o).gleaf = *(*so).first.add(1);
                (*o).kleaf = *(*so).first.add(2);
                return ord_pair_open(scan, &mut *(so), err);
            }
            (*o).g = ordm_open_from_impl(crate::amscan::ord_merge::OrdmOpenFromImplArgs {
                prev: ptr::null_mut(),
                src: (*o).src,
                leaf: *(*so).first.add(1),
                rows: ORD_ROWS,
                desc: (*o).desc,
                nulls_first: (*o).desc,
                collid: 0,
                b: ptr::null(),
                cxt: (*o).cxt,
                err,
            })?;
            if !(*o).g.is_null() && (sift_ordm_ends(&*(*o).g) || sift_ordm_compact((*o).g)) {
                (*o).g = ptr::null_mut();
            }
            Ok(())
        })();
        sift_r3_mcxt_switch(old);
        body
    }
}
unsafe fn ord_remember(
    o: *mut ColOrd,
    key: i64,
    isnull: bool,
    tid: &CItemPointerData,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let m = OrdMark {
            g: (*o).gcur,
            key,
            isnull,
            tid: *tid,
        };
        if (*o).mfile.is_null() && (*o).nmark >= (*o).cmark {
            let ncap = ((*o).cmark * 2).max(64);
            if ncap as usize * size_of::<OrdMark>() > ord_budget() {
                check_status(sift_host_buffile_create_temp(
                    false,
                    (&raw mut (*o).mfile).cast(),
                    err,
                ))?;
                (*o).mbase = 0;
                for i in 0..(*o).nmark as usize {
                    check_status(sift_host_buffile_seek(
                        (*o).mfile.cast(),
                        0,
                        (i * size_of::<OrdMark>()) as i64,
                        0,
                        err,
                    ))?;
                    check_status(sift_host_buffile_write(
                        (*o).mfile.cast(),
                        (*o).mark.add(i).cast(),
                        size_of::<OrdMark>(),
                        err,
                    ))?;
                }
                let _ = pfree_try(((*o).mark as *mut u8).cast(), err);
                (*o).mark = ptr::null_mut();
                (*o).cmark = 0;
            } else {
                let bytes = ncap as usize * size_of::<OrdMark>();
                let np = if (*o).mark.is_null() {
                    sift_host_alloc_huge((*o).cxt, bytes, 0, false, err)
                } else {
                    sift_host_realloc_huge((*o).mark.cast(), bytes, err)
                };
                if np.is_null() {
                    return Err(SiftStatus::ErrOom);
                }
                (*o).mark = np as *mut OrdMark;
                (*o).cmark = ncap;
            }
        }
        if !(*o).mfile.is_null() {
            let off = (((*o).mbase + (*o).nmark as u64) as usize * size_of::<OrdMark>()) as i64;
            check_status(sift_host_buffile_seek((*o).mfile.cast(), 0, off, 0, err))?;
            check_status(sift_host_buffile_write(
                (*o).mfile.cast(),
                (&raw const m).cast(),
                size_of::<OrdMark>(),
                err,
            ))?;
            (*o).nmark += 1;
        } else {
            *(*o).mark.add((*o).nmark as usize) = m;
            (*o).nmark += 1;
        }
        (*o).replay = (*o).nmark;
        Ok(())
    }
}
unsafe fn ord_give(
    scan: *mut sift_abi::HostIndexScan,
    o: *mut ColOrd,
    key: i64,
    isnull: bool,
    tid: &CItemPointerData,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        if (*o).marked {
            ord_remember(o, key, isnull, tid, err)?;
        }
        ord_fill_pg(crate::amscan::pg::OrdFillPgArgs {
            scan,
            ktup: (*o).ktup,
            ntup: (*o).ntup,
            otype: (*o).otype,
            gtype: (*o).gtype,
            koff: (*o).koff,
            goff: (*o).goff,
            goffn: (*o).goffn,
            pair: (*o).pair,
            g: (*o).gcur,
            key,
            isnull,
            tid,
        });
        Ok(())
    }
}
pub(crate) unsafe fn ordered_next_impl(
    scan: *mut sift_abi::HostIndexScan,
    so: *mut ColScanOpaqueC,
    dir: c_int,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut o = (*so).ord as *mut ColOrd;
        if !o.is_null() && (*o).marked && (*o).replay < (*o).nmark {
            let i = (*o).replay;
            (*o).replay += 1;
            let m = if (*o).mfile.is_null() {
                *(*o).mark.add(i as usize)
            } else {
                let mut tmp = core::mem::zeroed::<OrdMark>();
                let off = (((*o).mbase + i as u64) as usize * size_of::<OrdMark>()) as i64;
                check_status(sift_host_buffile_seek((*o).mfile.cast(), 0, off, 0, err))?;
                check_status(sift_host_buffile_read_exact(
                    (*o).mfile.cast(),
                    (&raw mut tmp).cast(),
                    size_of::<OrdMark>(),
                    err,
                ))?;
                tmp
            };
            ord_fill_pg(crate::amscan::pg::OrdFillPgArgs {
                scan,
                ktup: (*o).ktup,
                ntup: (*o).ntup,
                otype: (*o).otype,
                gtype: (*o).gtype,
                koff: (*o).koff,
                goff: (*o).goff,
                goffn: (*o).goffn,
                pair: (*o).pair,
                g: m.g,
                key: m.key,
                isnull: m.isnull,
                tid: &m.tid,
            });
            return Ok(true);
        }
        if o.is_null() {
            check_status(ord_check_open_pg_try(scan, (*so).ordpair, err))?;
            ord_open(scan, so, dir < 0, err)?;
            o = (*so).ord as *mut ColOrd;
            if (*o).g.is_null() && !(*o).pair {
                ord_sort(scan, o, err)?;
            }
        }
        if !(*o).sort.is_null() {
            let (mut g, mut key, mut isnull) = (0i64, 0i64, false);
            let mut tid = core::mem::zeroed::<CItemPointerData>();
            let mut has = false;
            check_status(ord_sort_next_pg_try(
                crate::amscan::pg::OrdSortNextPgTryArgs {
                    sort: (*o).sort,
                    sget: (*o).sget,
                    g: &mut g,
                    k: &mut key,
                    knull: &mut isnull,
                    tid: &mut tid,
                    out: &mut has,
                    err,
                },
            ))?;
            if !has {
                return Ok(false);
            }
            (*o).gcur = g;
            ord_give(scan, o, key, isnull, &tid, err)?;
            return Ok(true);
        }
        if (*o).pair && !(*o).bygroup {
            if (*o).left == 0 {
                return Ok(false);
            }
            (*o).left -= 1;
            let r = *(*o).rows.add((*o).idx as usize);
            (*o).idx += (*o).step as i64;
            (*o).gcur = r.g;
            let tid = key_to_tid_d(r.tid);
            ord_give(scan, o, r.k, r.knull, &tid, err)?;
            return Ok(true);
        }
        if !(*o).pair && (*o).g.is_null() {
            while (*o).left == 0 {
                let r = (*o).run;
                (*o).run += 1;
                if r >= 2 {
                    return Ok(false);
                }
                (*o).nullrun = (r == 0) == (*o).desc;
                (*o).left = if (*o).nullrun {
                    (*o).nnulls
                } else {
                    (*o).npairs
                };
                (*o).step = if (*o).desc { -1 } else { 1 };
                (*o).idx = if (*o).desc { (*o).left as i64 - 1 } else { 0 };
            }
            (*o).left -= 1;
            if (*o).nullrun {
                let t = *(*o).nulls.add((*o).idx as usize);
                (*o).idx += (*o).step as i64;
                let tid = key_to_tid_d(t);
                ord_give(scan, o, 0, true, &tid, err)?;
            } else {
                let p = *(*o).pairs.add((*o).idx as usize);
                (*o).idx += (*o).step as i64;
                let tid = key_to_tid_d(p.tid);
                ord_give(scan, o, p.key, false, &tid, err)?;
            }
            return Ok(true);
        }
        let want_itup = ord_want_itup(scan);
        loop {
            let (mut key, mut isnull) = (0i64, false);
            let mut tid = core::mem::zeroed::<CItemPointerData>();
            let mut st;
            if (*o).ahead {
                key = (*o).a_key;
                isnull = (*o).a_null;
                tid = (*o).a_tid;
                st = (*o).a_st;
                (*o).ahead = false;
            } else {
                while (*o).g.is_null()
                    || !ordm_next_impl((*o).g, &mut key, &mut isnull, &mut tid, err)?
                {
                    if !(*o).pair || !ord_next_group(o, err)? {
                        return Ok(false);
                    }
                }
                st = ordm_state_impl((*o).g, &tid, err)?;
            }
            if st == SIFT_GORD_DEAD {
                (*o).ahead = ordm_next_impl(
                    (*o).g,
                    &mut (*o).a_key,
                    &mut (*o).a_null,
                    &mut (*o).a_tid,
                    err,
                )?;
                if (*o).ahead {
                    (*o).a_st = ordm_state_impl((*o).g, &(*o).a_tid, err)?;
                }
                if !sift_ordm_repeated(&*(*o).g) {
                    continue;
                }
                if want_itup {
                    st = SIFT_GORD_UNKNOWN;
                }
            }
            if st == SIFT_GORD_UNKNOWN || (want_itup && st == SIFT_GORD_CHECK) {
                let (mut hkey, mut hnull, mut vis) = (0i64, false, false);
                check_status(ord_heap_key_pg_try(
                    crate::amscan::pg::OrdHeapKeyPgTryArgs {
                        scan,
                        so,
                        pair: (*o).pair,
                        otype: (*o).otype,
                        gtype: (*o).gtype,
                        gcur: (*o).gcur,
                        t: &tid,
                        key: &mut hkey,
                        isnull: &mut hnull,
                        out: &mut vis,
                        err,
                    },
                ))?;
                if !vis || hnull != isnull || (!isnull && hkey != key) {
                    continue;
                }
            }
            ord_give(scan, o, key, isnull, &tid, err)?;
            return Ok(true);
        }
    }
}
pub(crate) unsafe fn ordered_end_impl(
    so: *mut ColScanOpaqueC,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let o = (*so).ord as *mut ColOrd;
        if o.is_null() {
            return Ok(());
        }
        if !(*o).sort.is_null() {
            ord_sort_end_pg((*o).sort, (*o).sput, (*o).sget);
        }
        if !(*o).mfile.is_null() {
            sift_host_buffile_close((*o).mfile.cast());
        }
        if !(*o).src.is_null() {
            (*so).dirty_rows += (*sift_col_counters((*o).src.cast())).dirty_rows as i64;
            check_status(sift_rs_col_close((*o).src.cast(), err))?;
        }
        sift_r3_mcxt_delete((*o).cxt);
        (*so).ord = ptr::null_mut();
        Ok(())
    }
}
pub fn sift_col_ordered_type(oid: u32) -> bool {
    matches!(
        oid,
        INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID
    )
}
pub unsafe fn sift_col_ordered_mark(so: *mut ColScanOpaqueC) {
    unsafe {
        let o = (*so).ord as *mut ColOrd;
        if !(*o).mfile.is_null() {
            (*o).mbase = if (*o).nmark == (*o).replay {
                0
            } else {
                (*o).mbase + (*o).replay as u64
            };
        } else if (*o).replay > 0 {
            let keep = ((*o).nmark - (*o).replay) as usize;
            if keep > 0 {
                ptr::copy((*o).mark.add((*o).replay as usize), (*o).mark, keep);
            }
        }
        (*o).nmark -= (*o).replay;
        (*o).replay = 0;
        (*o).marked = true;
    }
}
pub unsafe fn sift_col_ordered_restore(so: &ColScanOpaqueC) {
    unsafe { (*(so.ord as *mut ColOrd)).replay = 0 };
}
