use crate::abi::bm::{SiftColFillC, SiftConnStampC, SiftMemTrackerC};
use crate::core::SiftColBatchC;
use crate::core::batch_copy::sift_rs_cbatch_add_scoped_rows;
use crate::host::{sift_rs_r3_sw_finish, sift_rs_r3_sw_write};
use crate::leaf::pg;
use crate::seg::DictLookC;
use crate::seg::probe::SegmentHeapProbe;
use crate::seg::segment::Segment;
use crate::table::col::gorder::StringInfoDataC;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CStreamWriter;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::frame::CSiftFfiFrame;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_core::sys::root::extent::SiftExtent;
pub(crate) const SIFT_LIVE_HDR_BYTES: u64 = 8;
pub(crate) use sift_pg_base::pg::externs::sift_pg_raise_status;
unsafe extern "C" {
    pub(crate) fn sift_f1b1_seg_corrupt_raise(rel: *mut HostRel, seg_gen: u64, msg: *const c_char) -> !;
    pub(crate) static work_mem: c_int;
    pub(crate) static maintenance_work_mem: c_int;
}
pub(crate) unsafe fn seg_gen_rs_call<F: FnOnce(&mut SiftErrBuf) -> SiftStatus>(
    rel: Option<&HostRel>,
    seg_gen: u64,
    f: F,
) {
    unsafe {
        let mut frame = CSiftFfiFrame::default();
        let mut eb = SiftErrBuf::default();
        let st =
            sift_pg_base::guard::framed(&raw mut frame, rel.map_or(core::ptr::null_mut(), HostRel::as_ptr), || {
                f(&mut eb)
            });
        if st != SiftStatus::Ok {
            if st == SiftStatus::ErrCorruptIndex
                && !eb.has_report()
                && let Some(rel) = rel
            {
                sift_f1b1_seg_corrupt_raise(
                    rel.as_ptr(),
                    seg_gen,
                    sift_pg_base::guard::damage_of(&eb).message_buffer().as_ptr().cast(),
                );
            }
            sift_pg_raise_status((&raw mut frame).cast(), st, &eb);
        }
    }
}
pub unsafe extern "C" fn sift_rs_b1_cb_void(id: u32, a: *mut c_void, b: *mut c_void, u0: u32, u1: u32, u2: u32) {
    unsafe {
        match id {
            0 => {
                crate::conn::pg::dispatch::sift_conn_fill_end(b.cast::<crate::abi::bm::SiftColFillC>().as_mut());
                pg_global::result(|| crate::scope::fill::sift_rs_scope_fill_end(a.cast()));
            }
            1 => {
                pg_global::result(|| crate::conn::pg::dispatch::conn_fill_batch_rs(&mut *a.cast(), &mut *b.cast()));
            }
            2 => {
                pg_global::result(|| crate::conn::pg::dispatch::conn_fill_end_rs(&mut *a.cast()));
            }
            3 => {
                seg_result(Segment::from_ref(&*a.cast()), |s| crate::seg::core::cseg_unit_fill(s, u0, u1, u2));
            }
            _ => {
                pg_global::result(|| {
                    crate::guard::take_raw_box(a.cast::<SegmentHeapProbe<'_>>()).map_or(Ok(()), |probe| probe.close())
                });
            }
        }
    }
}
pub unsafe extern "C" fn sift_rs_b1_cb_u64(
    id: u32,
    a: *const c_void,
    b: *const c_void,
    i0: i64,
    u0: u64,
    c: *mut c_void,
) -> u64 {
    unsafe {
        match id {
            0 => {
                use sift_pg_base::pg::McxtOps;
                let mut o = ptr::null_mut();
                seg_result(Segment::from_ref(&*a.cast()), |s| {
                    o = crate::seg::dict::dict_load(
                        s,
                        i0 as c_int,
                        sift_pg_base::pg::McxtRef::from_raw(b.cast::<HostMemCtx>().cast_mut()),
                    )?;
                    Ok(())
                });
                o as usize as u64
            }
            1..=5 => {
                use crate::seg::dict::{borrow_lookup, look_bytes, look_lazy_left};
                use crate::seg::dict_search_exports::{look_find, look_match};
                use sift_pg_base::guard::{opt_slice, opt_slice_mut};
                let owner = &*a.cast::<sift_pg_col::host::types::DictLookup<'_>>();
                let rel = (*a.cast::<DictLookC<'_>>()).seg.index;
                let mut result = 0;
                pg_result(rel, || {
                    if id == 1 {
                        result = look_find(owner, opt_slice(b.cast(), u0 as usize))? as u64;
                        return Ok(());
                    }
                    let mut l = borrow_lookup(owner);
                    if id <= 3 {
                        let words = opt_slice_mut(c.cast(), l.n.div_ceil(64) as usize);
                        result = u64::from(look_match(
                            &mut l,
                            i0 as c_int,
                            opt_slice(b.cast(), u0 as usize),
                            words,
                            id == 3,
                        )?);
                    } else {
                        let publish = |bytes: &[u8]| {
                            c.cast::<u32>().write_unaligned(bytes.len() as u32);
                            bytes.as_ptr().cast()
                        };
                        let data = if id == 5 && !look_lazy_left(&l) {
                            crate::seg::dict_exports::with_entry(Segment::for_lookup(&l), l.col, u0 as u32, publish)?
                        } else {
                            let bytes = look_bytes(&mut l, u0 as u32)?;
                            if id == 5 {
                                c.cast::<u32>().write_unaligned(bytes.len() as u32);
                                sift_pg_base::guard::write_slice(b.cast_mut().cast(), bytes);
                                b
                            } else {
                                publish(bytes)
                            }
                        };
                        result = data as usize as u64;
                    }
                    Ok(())
                });
                result
            }
            6 | 7 => {
                let mut o_u64 = 0u64;
                seg_result(Segment::from_ref(&*a.cast()), |s| {
                    let g = &mut *b.cast::<crate::seg::GOrdLeafC>().cast_mut();
                    if id == 6 {
                        o_u64 = u64::from(crate::seg::probe::probe_ok(s, g, i0 as c_int)?);
                    } else {
                        o_u64 = SegmentHeapProbe::open(s, g, i0 as c_int)?
                            .map_or(0, |probe| Box::into_raw(Box::new(probe)) as usize as u64);
                    }
                    Ok(())
                });
                o_u64
            }
            _ => {
                let mut o = false;
                pg_global::result(|| {
                    match (&*a.cast::<SegmentHeapProbe<'_>>()).key(u0)? {
                        Some(k) => {
                            c.cast::<i64>().write_unaligned(k);
                            o = true;
                        }
                        None => o = false,
                    }
                    Ok(())
                });
                u64::from(o)
            }
        }
    }
}
pub(crate) unsafe fn sift_r3_si_init(cx: &HostMemCtx, si: &mut StringInfoDataC) -> Result<(), sift_host::SiftError> {
    unsafe { pg::memory_context_switch_to(cx.as_ptr().cast(), ptr::from_mut(si).cast()) }
}
pub(crate) fn pg_mem_init_sub(
    mt: &mut SiftMemTrackerC,
    name: &'static CStr,
    cx: McxtRef<'_>,
    budget: usize,
) -> Result<(), SiftError> {
    unsafe { pg::scan_mem_init_sub(ptr::from_mut(mt).cast(), name.as_ptr().cast(), cx.as_ptr().cast(), budget as u64) }
}
pub(crate) fn pg_mem_assert_within(mt: &mut SiftMemTrackerC) -> Result<(), SiftError> {
    unsafe { pg::scan_mem_assert_within(ptr::from_mut(mt).cast()) }
}
pub(crate) unsafe fn sift_r3_mem_rebase(t: &mut SiftMemTrackerC) -> Result<(), sift_host::SiftError> {
    unsafe { pg::mem_rebase(ptr::from_mut(t).cast()) }
}
#[inline]
pub(crate) unsafe fn sift_r3_mem_pressure(t: &mut SiftMemTrackerC, exact: bool) -> c_int {
    unsafe { crate::host::sift_mem_pressure(ptr::from_mut(t).cast(), exact) }
}
pub(crate) unsafe fn sift_r3_sw_write(sw: &mut CStreamWriter, data: &[u8]) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_rs_r3_sw_write(sw, data.as_ptr(), data.len())) }
}
pub(crate) unsafe fn sift_r3_sw_finish(sw: &mut CStreamWriter) -> Result<&[SiftExtent], SiftError> {
    let mut n = 0;
    let mut ext = ptr::null_mut();
    unsafe {
        sift_pg_base::host_result!(sift_rs_r3_sw_finish(sw, &mut n, &mut ext))?;
        Ok(sift_pg_base::guard::opt_slice(ext.cast(), n as usize))
    }
}
pub(crate) unsafe fn sift_r3_fill_stamp(
    fill: &SiftColFillC,
    idx: c_int,
    out: &mut SiftConnStampC,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::stamp(ptr::from_mut(out).cast(), ptr::from_ref(fill).cast(), i64::from(idx)) }.map(|_| ())
}
pub(crate) unsafe fn sift_r3_fill_scope_journals(
    fill: &SiftColFillC,
    scope: c_int,
) -> Result<c_int, sift_host::SiftError> {
    let c = unsafe { pg::scope_journals(ptr::from_ref(fill).cast(), i64::from(scope)) }?;
    Ok(c as i64 as c_int)
}
pub(crate) unsafe fn sift_r3_fill_scope_stamp(
    fill: &SiftColFillC,
    scope: c_int,
    journal: c_int,
    out: &mut SiftConnStampC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        pg::scope_stamp(ptr::from_mut(out).cast(), ptr::from_ref(fill).cast(), i64::from(scope), i64::from(journal))
    }
    .map(|_| ())
}
#[inline]
pub(crate) unsafe fn sift_r3_ord_add_scoped_rows(
    dst: &mut SiftColBatchC,
    refs: &[crate::order::RowRefC],
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_rs_cbatch_add_scoped_rows(
            dst,
            refs.as_ptr().cast(),
            core::mem::size_of::<crate::order::RowRefC>(),
            refs.len() as u32,
            -1,
            0,
            ptr::null(),
            err,
        )
    }
}
pub(crate) use crate::seg_write::sift_rs_colw_add as sift_r3_ord_colw_add;
pub(crate) unsafe fn sift_r3_ord_batch_add_from(
    dst: &mut SiftColBatchC,
    src: &SiftColBatchC,
    r: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { pg::cbatch_add_from(ptr::from_mut(dst).cast(), ptr::from_ref(src).cast(), u64::from(r)) }
}
pub(crate) unsafe fn sift_r3_ord_first_unit(
    ctx: &crate::order::OrderCtxC,
    seg: Segment<'_>,
    lo: &crate::order::BoundKeyC,
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::store::eng::sift_colk_first_unit(ctx, &*ptr::from_ref(seg.record()).cast(), lo)
        })
    }
}
pub(crate) unsafe fn sift_r3_ord_unit_head(
    ctx: &crate::order::OrderCtxC,
    seg: Segment<'_>,
    u: u32,
    bk: &mut crate::order::BoundKeyC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::store::eng::sift_colk_unit_head(ctx, &*ptr::from_ref(seg.record()).cast(), u, bk)
        })
    }
}
pub(crate) unsafe fn sift_r3_ord_index_cut(
    index: &HostRel,
    cut_out: &mut [c_int; crate::abi::bm::SIFT_COL_CUT_MAX],
) -> Result<c_int, sift_host::SiftError> {
    let c = unsafe { pg::col_rel(index.as_ptr().cast(), cut_out.as_mut_ptr().cast()) }?;
    Ok(c as c_int)
}
pub(crate) use crate::leaf::segment_hooks::*;
pub(crate) unsafe fn seg_result<'s, T: Default>(
    seg: Segment<'s>,
    f: impl FnOnce(Segment<'s>) -> Result<T, sift_host::SiftError>,
) -> T {
    let mut out = T::default();
    unsafe {
        seg_gen_rs_call(seg.index.as_ref(), seg.entry.seg_gen, |eb| {
            crate::guard::run_ffi(eb, || {
                out = f(seg)?;
                Ok(())
            })
        })
    };
    out
}
