//! PostgreSQL execution leaf helpers (`sift_pg_*`) ported from `postgres/exec/agg/window.c`.

use crate::group::abi::CSiftAggGroup;
use crate::hash::fused::{
    CSiftFusedDistinct, CSiftFusedIter, sift_fused_create_ex, sift_fused_iter_init_ex, sift_fused_iter_next,
    sift_fused_set_budget,
};
use crate::pipe::stream_exec::CSiftAggFifo;
use crate::scan::vet::CSiftAggVet;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::{SiftAggGroup, SiftAggVet, SiftBatchSel, SiftFusedDistinct, SiftVec};
use sift_abi::{HostMemCtx, HostSlot, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{externs as pge, pg_try_call};
use sift_pg_sys::pg;

const SIFT_BUDGET_HASH_MEM: i32 = 1;
const FUSED_RADIX_CAP: i64 = 1 << 16;
const VISIBILITYMAP_ALL_VISIBLE: u8 = 0x01;

#[cfg(feature = "testing")]
#[repr(C)]
struct CSiftMemTrackerSample {
    _head: [u8; 64],
    sample_cnt: u64,
    sample_mask: u64,
}

#[cfg(feature = "testing")]
unsafe extern "C" {
    static mut sift_du_stats: c_void;
}

#[inline]
fn write_status(res: Result<(), SiftError>, err: *mut SiftErrBuf) -> SiftStatus {
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { sift_pg_base::guard::write_error(err, &e) },
    }
}

pub(crate) fn sift_pg_rw_fifo(
    ptr0: *mut u8,
    ptr1: *mut u8,
    ptr2: *mut u8,
    ptr3: *mut u8,
    ptr4: *mut bool,
    ptr5: *mut *mut HostSlot,
    value0: u64,
    value1: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let saved_cx = unsafe { pge::CurrentMemoryContext };
    let res = unsafe {
        pg_try_call(|| {
            if value0 == 0 {
                let g = &mut *ptr0.cast::<CSiftAggGroup>();
                let h = ptr2.cast::<CSiftAggFifo>();
                let sp = &*g.spec;
                let nkeys = sp.keys.count();
                let naggs = sp.calls.count();
                pge::CurrentMemoryContext = ptr1.cast();
                let d = pg::tuple_desc(nkeys + naggs, |d| {
                    let keys: &[_] = &sp.keys;
                    let calls: &[_] = &sp.calls;
                    for i in 0..nkeys {
                        let typid = if !g.gkeys.is_null() && crate::host::genkeys_sift_agg_genkeys_is(&*g.gkeys, i) {
                            crate::host::sift_agg_genkeys_typid(PgRef::from_raw(g.gkeys.cast()), i)
                        } else {
                            keys[i as usize].typid
                        };
                        pg::TupleDescInitEntry(d, (i + 1) as i16, ptr::null(), typid, -1, 0);
                    }
                    for j in 0..naggs {
                        pg::TupleDescInitEntry(
                            d,
                            (nkeys + j + 1) as i16,
                            ptr::null(),
                            calls[j as usize].restype,
                            -1,
                            0,
                        );
                    }
                });
                crate::host::sift_agg_fifo_open(PgRef::from_raw(h), PgRef::from_raw(ptr1.cast()));
                *ptr5 = pg::MakeSingleTupleTableSlot(d, &raw const pg::TTSOpsMinimalTuple).cast();
                pge::CurrentMemoryContext = (*h).row_cx;
                while crate::host::group_tables_next(
                    PgRef::from_raw(g),
                    PgRef::from_raw(ptr3.cast::<usize>()),
                    PgRef::from_raw(ptr4),
                ) {
                    crate::host::sift_agg_fifo_put(
                        PgRef::from_raw(h),
                        PgRef::from_raw(d.cast()),
                        PgRef::from_raw(ptr3.cast::<usize>()),
                        PgRef::from_raw(ptr4),
                    );
                }
            } else {
                let sl_opt = crate::host::sift_agg_fifo_get(
                    PgRef::from_raw(ptr0.cast::<CSiftAggFifo>()),
                    PgRef::from_raw(ptr1.cast()),
                );
                *value1 = u64::from(sl_opt.is_some());
                if let Some(sl_ref) = sl_opt {
                    let sl = sl_ref.as_ptr().cast::<pg::TupleTableSlot>();
                    let d = (*sl).tts_tupleDescriptor;
                    let natts = sift_pg_sys::pg_tupdesc_natts(d.cast()).max(0) as usize;
                    if i32::from((*sl).tts_nvalid) < natts as i32
                        && let Some(get) = (*(*sl).tts_ops).getsomeattrs
                    {
                        get(sl, natts as c_int);
                    }
                    let (src_vals, src_nulls) =
                        (opt_slice((*sl).tts_values, natts), opt_slice((*sl).tts_isnull, natts));
                    let (out_vals, out_nulls) =
                        (opt_slice_mut(ptr2.cast::<usize>(), natts), opt_slice_mut(ptr3.cast::<bool>(), natts));
                    for c in 0..natts {
                        let isnull = src_nulls[c];
                        out_nulls[c] = isnull;
                        out_vals[c] = if isnull {
                            0
                        } else {
                            let att = sift_pg_sys::pg_tupdesc_full_attr(d.cast(), c);
                            let byval = sift_pg_sys::pg_att_byval(att);
                            let len = i32::from(sift_pg_sys::pg_att_len(att));
                            pg::datumCopy(src_vals[c], byval, len)
                        };
                    }
                }
            }
        })
    };
    unsafe { pge::CurrentMemoryContext = saved_cx };
    write_status(res, err)
}

pub(crate) fn sift_pg_vet_fetch(
    ptr0: *mut SiftAggVet,
    value0: u64,
    value1: u64,
    value2: *mut u64,
    value3: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let v = &*ptr0.cast::<CSiftAggVet>();
                if value0 == 3 {
                    let blk = value1 as u32;
                    let off = *value2 as u16;
                    let mut tid = pg::ItemPointerData {
                        ip_blkid: pg::BlockIdData { bi_hi: (blk >> 16) as u16, bi_lo: blk as u16 },
                        ip_posid: off,
                    };
                    let mut ag = false;
                    let mut dd = false;
                    *value3 = u64::from(pg::table_index_fetch_tuple(
                        v.fetch.cast(),
                        &raw mut tid,
                        v.snap.cast(),
                        v.slot.cast(),
                        &raw mut ag,
                        &raw mut dd,
                    ));
                } else {
                    let blk = (value1 >> 16) as u32;
                    let off = (value1 & 0xFFFF) as u16;
                    let mut tid = pg::ItemPointerData {
                        ip_blkid: pg::BlockIdData { bi_hi: (blk >> 16) as u16, bi_lo: blk as u16 },
                        ip_posid: off,
                    };
                    let mut ag = false;
                    let mut dd = false;
                    let found = pg::table_index_fetch_tuple(
                        v.fetch.cast(),
                        &raw mut tid,
                        v.snap.cast(),
                        v.slot.cast(),
                        &raw mut ag,
                        &raw mut dd,
                    );
                    *value2 = u64::from(found);
                    if found {
                        let tts = &*v.slot.cast::<pg::TupleTableSlot>();
                        let b = (u32::from(tts.tts_tid.ip_blkid.bi_hi) << 16) | u32::from(tts.tts_tid.ip_blkid.bi_lo);
                        *value3 = (u64::from(b) << 16) | u64::from(tts.tts_tid.ip_posid);
                    }
                }
            })
        },
        err,
    )
}

pub(crate) fn sift_pg_mem(ptr0: *mut u8, value0: u64, value1: u64, err: *mut SiftErrBuf) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                if value0 == 0 {
                    let g = &mut *ptr0.cast::<CSiftAggGroup>();
                    let name = if value1 != 0 { c"agg_group" } else { c"agg_group_nospill" };
                    crate::host::sift_mem_init_slice(
                        (&raw mut g.mt).cast(),
                        name.as_ptr(),
                        g.cx,
                        false,
                        SIFT_BUDGET_HASH_MEM,
                        g.budget as usize,
                    );
                } else {
                    #[cfg(feature = "testing")]
                    if value1 != 0 {
                        crate::host::sift_mem_assert_within(ptr0.cast());
                    } else {
                        let t = &mut *ptr0.cast::<CSiftMemTrackerSample>();
                        let cnt = t.sample_cnt;
                        t.sample_cnt = cnt.wrapping_add(1);
                        if (cnt & t.sample_mask) == 0 {
                            crate::host::sift_mem_assert_sample(ptr0.cast::<sift_abi::HostMemTracker>().as_ref());
                        }
                    }
                    let _ = value1;
                }
            })
        },
        err,
    )
}

pub(crate) fn sift_pg_fused_create(
    ptr0: *mut HostMemCtx,
    ptr1: *mut *mut SiftFusedDistinct,
    value1: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let cap = crate::c::limit_of(c"dist_fused_radix", FUSED_RADIX_CAP) as u64;
                let f = sift_fused_create_ex(ptr0, value1, cap);
                #[cfg(feature = "testing")]
                crate::hash::fused::sift_fused_set_stats(f, (&raw mut sift_du_stats).cast());
                *ptr1 = f.cast();
            })
        },
        err,
    )
}

pub(crate) fn sift_pg_fused_each(
    ptr0: *mut SiftFusedDistinct,
    ptr1: *const u8,
    ptr2: *mut u8,
    value1: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let f = ptr0.cast::<CSiftFusedDistinct>();
                sift_fused_set_budget(f.as_mut(), value1);
                let mut it = CSiftFusedIter { bucket: 0, idx: 0, drain: false };
                let limit = crate::c::limit_of(c"dist_final_scratch", i64::from(u32::MAX)) as u64;
                sift_fused_iter_init_ex(f, &raw mut it, false, limit);
                let visit: unsafe extern "C" fn(*mut c_void, u32, u64, u64) = ptr::read((&raw const ptr1).cast());
                let mut gid = 0u32;
                let mut val = 0u64;
                let mut mask = 0u64;
                while sift_fused_iter_next(f, &raw mut it, &raw mut gid, &raw mut val, &raw mut mask) {
                    visit(ptr2.cast(), gid, val, mask);
                }
            })
        },
        err,
    )
}

pub(crate) fn sift_pg_cells_enter(
    ptr0: *mut SiftAggGroup,
    ptr1: *const SiftBatchSel,
    ptr2: *mut *mut u8,
    ptr3: *const SiftVec,
    ptr4: *mut *mut HostMemCtx,
    value0: u64,
    value1: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut saved_cx = unsafe { pge::CurrentMemoryContext };
    let res = unsafe {
        pg_try_call(|| {
            let g = &mut *ptr0.cast::<CSiftAggGroup>();
            pge::CurrentMemoryContext = g.cx;
            if value1 != 0 {
                if value0 == u64::MAX {
                    crate::group::filter_derive::group_filter_use(ptr0, ptr1.cast(), ptr3.cast());
                } else {
                    crate::group::filter_derive::group_filter_use_mask(ptr0, ptr1.cast(), ptr3.cast(), value0);
                }
            }
            if !g.spec.is_null() && (*g.spec).keys.count() > 0 && !g.gkeys.is_null() {
                let slot =
                    (*ptr2).cast::<Option<PgRef<'_, Option<PgRef<'_, crate::shared::exec_abi_vec::CSiftVec>>>>>();
                *slot = crate::host::sift_agg_genkeys_apply(
                    PgRef::from_raw(g.gkeys.cast()),
                    PgRef::from_raw(ptr1.cast()),
                    *slot,
                    true,
                );
            }
            *ptr4 = saved_cx;
            saved_cx = g.cx;
        })
    };
    unsafe { pge::CurrentMemoryContext = saved_cx };
    write_status(res, err)
}

pub(crate) fn sift_pg_vet(ptr0: *mut SiftAggVet, value1: u64, value2: *mut u64, err: *mut SiftErrBuf) -> SiftStatus {
    write_status(
        unsafe {
            pg_try_call(|| {
                let v = &mut *ptr0.cast::<CSiftAggVet>();
                let status = pg::visibilitymap_get_status(v.heap.cast(), value1 as u32, &raw mut v.vmbuf);
                *value2 = u64::from((status & VISIBILITYMAP_ALL_VISIBLE) != 0);
            })
        },
        err,
    )
}
