use crate::host::{pg_alloc_res, pg_mcxt_current, pg_pfree, raise_sift_err, unwrap_or_raise};
use crate::rank_abi::CSiftParHit;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_core::sys::shm::bm25_eval_par::{
    sift_rs_par_cas_claim, sift_rs_par_estimate, sift_rs_par_morsel_size, sift_rs_par_next_range,
    sift_rs_par_next_task, sift_rs_par_next_units, sift_rs_par_units_claimed,
};
const LATE: c_int = -1;
const SIFT_PAR_STREAM_CHUNK: usize = 512;
/// C-ABI mirror of `SiftPar` in `src/bm25/parallel.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPar {
    pub sh: *mut c_void,
    pub area: *mut sift_abi::PgDsaArea,
    pub slot: c_int,
}
/// C-ABI mirrors of `SiftFilterSB` and `SiftFilter` in `src/core/filter.h`.
pub use crate::eval_abi::{CSiftFilter, CSiftFilterSB};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct ParFilterHdr {
    nsb: i64,
    nrow: i64,
    exact_pages: i64,
    lossy_pages: i64,
    tuples: i64,
}
pub type SiftParNextCb =
    Option<unsafe extern "C" fn(*mut c_void, *mut CSiftParHit, c_int) -> c_int>;
pub type SiftParEmitCb = Option<unsafe extern "C" fn(*mut c_void, *const CSiftParHit) -> bool>;
use crate::dispatch::par::{
    par_atomic_ptr, par_attach_raw, par_call_emit_try, par_call_next_try, par_dsa_alloc_try,
    par_filter_publish_raw, par_filter_wait_raw, par_finish_raw, par_get_bind_raw, par_init_raw,
    par_nattached, par_nplanned, par_nslots, par_range_ptrs, par_reinit_free, par_set_bind_try,
    par_slot_info, par_slot_layout, par_slot_publish_try, par_stream_alloc_slot_try,
    par_stream_consume_chunk, par_stream_is_done, par_stream_mark_eof, par_stream_publish_chunk,
    par_stream_set_done, par_stream_wait_consumed, par_stream_wait_ready, par_theta_load,
    par_theta_raise, par_units_attach_raw, par_units_grow_try, par_units_publish_raw,
};
#[inline]
fn par_hit_before(a: &CSiftParHit, b: &CSiftParHit) -> bool {
    if a.score != b.score {
        a.score > b.score
    } else {
        a.key < b.key
    }
}
pub extern "C" fn sift_par_estimate(nworkers: c_int) -> usize {
    let (mut off, mut sz) = (0usize, 0usize);
    par_slot_layout(&mut off, &mut sz);
    sift_rs_par_estimate(off, sz, nworkers)
}
pub unsafe extern "C" fn sift_par_init(
    sh: *mut sift_abi::handles::SiftParShared,
    nworkers: c_int,
    nsb: u32,
) {
    let morsel = sift_rs_par_morsel_size(i64::from(nsb), nworkers + 1);
    unsafe { par_init_raw(sh.cast(), nworkers, nsb, morsel) };
}
pub unsafe extern "C" fn sift_par_reinit(
    sh: *mut sift_abi::handles::SiftParShared,
    area: *mut sift_abi::PgDsaArea,
    nworkers: c_int,
    nsb: u32,
) {
    unsafe {
        par_reinit_free(sh.cast(), area);
        sift_par_init(sh, nworkers, nsb);
    }
}
pub unsafe extern "C" fn sift_par_set_bind(
    sh: *mut sift_abi::handles::SiftParShared,
    area: *mut sift_abi::PgDsaArea,
    data: *const u8,
    len: usize,
) {
    unwrap_or_raise(unsafe { par_set_bind_try(sh.cast(), area, data, len) });
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_get_bind(par: *const CSiftPar, len: *mut usize) -> *const c_void {
    unsafe { par_get_bind_raw(par, len) }
}
pub unsafe extern "C" fn sift_par_attach(par: *mut CSiftPar) {
    unsafe {
        let slot = par_attach_raw(par);
        if slot >= par_nslots((&*par).sh.cast()) {
            raise_sift_err(SiftError::invariant(
                "sift: more parallel participants than planned",
            ));
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_next_range(arg: *mut c_void, lo: *mut u32, hi: *mut u32) -> bool {
    let (mut next_ptr, mut morsel, mut nsb) = (ptr::null(), 0u32, 0u32);
    unsafe {
        let par = &*arg.cast::<CSiftPar>();
        par_range_ptrs(par.sh.cast(), &mut next_ptr, &mut morsel, &mut nsb);
        sift_rs_par_next_range(next_ptr.cast(), morsel, nsb, lo, hi)
    }
}
pub unsafe fn sift_par_units_claim(par: *mut CSiftPar) -> bool {
    unsafe { sift_rs_par_cas_claim(par_atomic_ptr((&*par).sh, 1).cast()) }
}
pub unsafe extern "C" fn sift_par_next_units(
    par: *mut CSiftPar,
    nunit: i64,
    lo: *mut i64,
    hi: *mut i64,
) -> bool {
    unsafe {
        let par = &*par;
        par.slot != LATE
            && sift_rs_par_next_units(
                par_atomic_ptr(par.sh, 0).cast(),
                par_nplanned(par.sh.cast()),
                nunit,
                lo,
                hi,
            )
    }
}
pub unsafe fn sift_par_next_task(par: *mut CSiftPar, ntasks: i64, task: *mut i64) -> bool {
    unsafe {
        let par = &*par;
        par.slot != LATE && sift_rs_par_next_task(par_atomic_ptr(par.sh, 0).cast(), ntasks, task)
    }
}
pub unsafe fn sift_par_units_claimed(par: *const CSiftPar, nunit: i64) -> i64 {
    unsafe {
        let par = &*par;
        sift_rs_par_units_claimed(
            par_atomic_ptr(par.sh, 0).cast(),
            par_nplanned(par.sh.cast()),
            nunit,
        )
    }
}
pub unsafe fn sift_par_filter_claim(par: *mut CSiftPar) -> bool {
    unsafe { sift_rs_par_cas_claim(par_atomic_ptr((&*par).sh, 2).cast()) }
}
pub unsafe fn sift_par_theta(par: *const CSiftPar) -> f32 {
    unsafe { par_theta_load((&*par).sh) }
}
pub unsafe fn sift_par_raise_theta(par: *mut CSiftPar, theta: f32) {
    unsafe {
        let sh = (&*par).sh;
        if theta > par_theta_load(sh) {
            par_theta_raise(sh, theta);
        }
    }
}
pub unsafe fn sift_par_units_grow(
    par: *mut CSiftPar,
    ncur: i64,
    ncap: i64,
    width: usize,
) -> *mut c_void {
    unwrap_or_raise(unsafe { par_units_grow_try(par, ncur, ncap, width) })
}
pub unsafe fn sift_par_units_publish(par: *mut CSiftPar, nunit: i64) {
    unsafe { par_units_publish_raw(par, nunit) };
}
pub unsafe fn sift_par_units_attach(par: *mut CSiftPar, nunit: *mut i64) -> *mut c_void {
    unsafe { par_units_attach_raw(par, nunit) }
}
pub unsafe fn sift_par_filter_publish(par: *mut CSiftPar, f: *const CSiftFilter) {
    unsafe {
        let f = &*f;
        let sbbytes = (f.nsb as usize) * size_of::<CSiftFilterSB>();
        let rowbytes = (f.nrow as usize) * size_of::<[u64; SIFT_OFFMASK_WORDS]>();
        let hdr = ParFilterHdr {
            nsb: f.nsb,
            nrow: f.nrow,
            exact_pages: f.exact_pages,
            lossy_pages: f.lossy_pages,
            tuples: f.tuples,
        };
        let total = size_of::<ParFilterHdr>() + sbbytes + rowbytes;
        let (dp, dst_raw) = unwrap_or_raise(par_dsa_alloc_try((&*par).area, total));
        let dst_sl = opt_slice_mut(dst_raw.cast::<u8>(), total);
        sift_pg_base::guard::copy_opt(
            (&raw const hdr).cast::<u8>(),
            dst_sl.as_mut_ptr(),
            size_of::<ParFilterHdr>(),
        );
        if sbbytes > 0 {
            sift_pg_base::guard::copy_opt(
                f.sb.cast::<u8>(),
                dst_sl[size_of::<ParFilterHdr>()..].as_mut_ptr(),
                sbbytes,
            );
        }
        if rowbytes > 0 {
            sift_pg_base::guard::copy_opt(
                f.row.cast::<u8>(),
                dst_sl[size_of::<ParFilterHdr>() + sbbytes..].as_mut_ptr(),
                rowbytes,
            );
        }
        par_filter_publish_raw(par, dp);
    }
}
pub unsafe fn sift_par_filter_attach(
    par: *mut CSiftPar,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *mut CSiftFilter {
    unsafe {
        let f_ptr = unwrap_or_raise(pg_alloc_res::<CSiftFilter>(
            mcxt,
            size_of::<CSiftFilter>(),
            true,
            false,
        ));
        let f = &mut *f_ptr;
        let hdr_ptr = par_filter_wait_raw(par).cast::<ParFilterHdr>();
        let hdr = &*hdr_ptr;
        let sb_ptr = hdr_ptr.add(1).cast::<CSiftFilterSB>().cast_mut();
        f.sb = sb_ptr;
        f.nsb = hdr.nsb;
        f.capsb = hdr.nsb;
        f.row = sb_ptr
            .add(hdr.nsb as usize)
            .cast::<[u64; SIFT_OFFMASK_WORDS]>();
        f.nrow = hdr.nrow;
        f.caprow = hdr.nrow;
        f.exact_pages = hdr.exact_pages;
        f.lossy_pages = hdr.lossy_pages;
        f.tuples = hdr.tuples;
        f_ptr
    }
}
pub unsafe extern "C" fn sift_par_publish(par: *mut CSiftPar, hits: *const CSiftParHit, n: i64) {
    unsafe {
        if (&*par).slot != LATE {
            unwrap_or_raise(par_slot_publish_try(par, hits, n));
        }
    }
}
pub unsafe extern "C" fn sift_par_finish(par: *mut CSiftPar) -> bool {
    unsafe { (&*par).slot != LATE && par_finish_raw(par, false) }
}
pub(crate) unsafe fn par_collect_res(
    par: *mut CSiftPar,
) -> Result<(i64, *mut CSiftParHit), SiftError> {
    unsafe {
        let natt = par_nattached((&*par).sh);
        let mut total = 0i64;
        for i in 0..natt {
            let mut nh = 0i64;
            let (mut strm, mut addr) = (false, ptr::null());
            par_slot_info(par, i, &mut nh, &mut strm, &mut addr);
            total += nh;
        }
        let all = pg_alloc_res::<CSiftParHit>(
            pg_mcxt_current(),
            (total.max(1) as usize) * size_of::<CSiftParHit>(),
            false,
            true,
        )?;
        let all_sl = opt_slice_mut(all, total.max(0) as usize);
        let mut off = 0i64;
        for i in 0..natt {
            let mut nh = 0i64;
            let (mut strm, mut addr) = (false, ptr::null());
            par_slot_info(par, i, &mut nh, &mut strm, &mut addr);
            if nh > 0 {
                sift_pg_base::guard::copy_opt(
                    addr,
                    all_sl[off as usize..].as_mut_ptr(),
                    nh.max(0) as usize,
                );
                off += nh;
            }
        }
        Ok((off, all))
    }
}
pub unsafe extern "C" fn sift_par_collect(par: *mut CSiftPar, n: *mut i64) -> *mut CSiftParHit {
    let (cnt, hits) = unwrap_or_raise(unsafe { par_collect_res(par) });
    unsafe { *n = cnt };
    hits
}
pub(crate) unsafe fn par_stream_finish_res(
    par: *mut CSiftPar,
    next: SiftParNextCb,
    arg: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe {
        let (sh, slot) = {
            let p = &*par;
            (p.sh, p.slot)
        };
        if slot == LATE {
            return Ok(false);
        }
        if par_finish_raw(par, true) {
            return Ok(true);
        }
        let buf = par_stream_alloc_slot_try(par, SIFT_PAR_STREAM_CHUNK * size_of::<CSiftParHit>())?;
        loop {
            if par_stream_is_done(sh) {
                par_stream_mark_eof(sh, slot);
                break;
            }
            let n = match par_call_next_try(next, arg, buf, SIFT_PAR_STREAM_CHUNK as i32) {
                Ok(n) => n,
                Err(e) => {
                    par_stream_mark_eof(sh, slot);
                    return Err(e);
                }
            };
            if !par_stream_publish_chunk(sh, slot, n) || n == 0 {
                break;
            }
            par_stream_wait_consumed(sh, slot);
        }
        Ok(false)
    }
}
pub unsafe fn sift_par_needs_stream(par: *const CSiftPar, max_hits: i64) -> bool {
    unsafe {
        let natt = par_nattached((&*par).sh);
        let mut total = 0i64;
        for i in 0..natt {
            let mut nh = 0i64;
            let (mut strm, mut addr) = (false, ptr::null());
            par_slot_info(par, i, &mut nh, &mut strm, &mut addr);
            if strm {
                return true;
            }
            total += nh;
        }
        total > max_hits
    }
}
struct ParMergeSrc {
    kind: u8,
    slot: c_int,
    buf: *const CSiftParHit,
    pos: i64,
    n: i64,
}
impl ParMergeSrc {
    #[inline]
    fn cur(&self) -> &CSiftParHit {
        unsafe { &opt_slice(self.buf, self.n.max(0) as usize)[self.pos as usize] }
    }
}
unsafe fn par_src_refill(
    par: *mut CSiftPar,
    src: &mut ParMergeSrc,
    self_next: SiftParNextCb,
    self_arg: *mut c_void,
    self_buf: *mut CSiftParHit,
) -> Result<bool, SiftError> {
    unsafe {
        if src.pos < src.n {
            return Ok(true);
        }
        if src.kind == 0 {
            let n = par_call_next_try(self_next, self_arg, self_buf, SIFT_PAR_STREAM_CHUNK as i32)?;
            src.n = i64::from(n);
            src.buf = self_buf;
            src.pos = 0;
            return Ok(src.n > 0);
        }
        if src.kind == 2 {
            return Ok(false);
        }
        if src.n > 0 {
            par_stream_consume_chunk((&*par).sh, src.slot);
            src.n = 0;
        }
        let (mut buf, mut n) = (ptr::null(), 0i64);
        if !par_stream_wait_ready(par, src.slot, &mut buf, &mut n) {
            return Ok(false);
        }
        src.buf = buf;
        src.n = n;
        src.pos = 0;
        Ok(n > 0)
    }
}
fn heap_sift_down(heap: &mut [usize], mut i: usize, srcs: &[ParMergeSrc]) {
    let n = heap.len();
    loop {
        let l = 2 * i + 1;
        if l >= n {
            break;
        }
        let (r, mut best) = (l + 1, l);
        if r < n && par_hit_before(srcs[heap[r]].cur(), srcs[heap[l]].cur()) {
            best = r;
        }
        if !par_hit_before(srcs[heap[best]].cur(), srcs[heap[i]].cur()) {
            break;
        }
        heap.swap(i, best);
        i = best;
    }
}
pub(crate) unsafe fn par_merge_stream_res(
    par: *mut CSiftPar,
    self_next: SiftParNextCb,
    self_arg: *mut c_void,
    emit: SiftParEmitCb,
    emit_arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let (sh, par_slot) = {
            let p = &*par;
            (p.sh, p.slot)
        };
        let natt = par_nattached(sh).max(0) as usize;
        let self_buf = if self_next.is_some() {
            pg_alloc_res::<CSiftParHit>(
                pg_mcxt_current(),
                SIFT_PAR_STREAM_CHUNK * size_of::<CSiftParHit>(),
                false,
                false,
            )?
        } else {
            ptr::null_mut()
        };
        let mut srcs: Vec<ParMergeSrc> = Vec::with_capacity(natt);
        let mut heap: Vec<usize> = Vec::with_capacity(natt);
        let mut err_res: Result<(), SiftError> = Ok(());
        for i in 0..natt {
            let mut nh = 0i64;
            let (mut strm, mut addr) = (false, ptr::null());
            par_slot_info(par, i as i32, &mut nh, &mut strm, &mut addr);
            let mut src = if (i as i32) == par_slot && self_next.is_some() {
                ParMergeSrc {
                    kind: 0,
                    slot: i as i32,
                    buf: ptr::null(),
                    pos: 0,
                    n: 0,
                }
            } else if strm {
                ParMergeSrc {
                    kind: 1,
                    slot: i as i32,
                    buf: ptr::null(),
                    pos: 0,
                    n: 0,
                }
            } else {
                ParMergeSrc {
                    kind: 2,
                    slot: i as i32,
                    buf: if nh > 0 { addr } else { ptr::null() },
                    pos: 0,
                    n: nh,
                }
            };
            match par_src_refill(par, &mut src, self_next, self_arg, self_buf) {
                Ok(true) => {
                    srcs.push(src);
                    heap.push(i);
                }
                Ok(false) => srcs.push(src),
                Err(e) => {
                    err_res = Err(e);
                    break;
                }
            }
        }
        if err_res.is_ok() {
            let mut idx = heap.len() / 2;
            while idx > 0 {
                idx -= 1;
                heap_sift_down(&mut heap, idx, &srcs);
            }
            while !heap.is_empty() {
                let top = heap[0];
                let h = *srcs[top].cur();
                srcs[top].pos += 1;
                let keep = match par_call_emit_try(emit, emit_arg, &h) {
                    Ok(k) => k,
                    Err(e) => {
                        err_res = Err(e);
                        break;
                    }
                };
                if !keep {
                    break;
                }
                match par_src_refill(par, &mut srcs[top], self_next, self_arg, self_buf) {
                    Ok(true) => heap_sift_down(&mut heap, 0, &srcs),
                    Ok(false) => {
                        let last = heap.pop().unwrap_or(0);
                        if !heap.is_empty() {
                            heap[0] = last;
                            heap_sift_down(&mut heap, 0, &srcs);
                        }
                    }
                    Err(e) => {
                        err_res = Err(e);
                        break;
                    }
                }
            }
        }
        par_stream_set_done(sh);
        if !self_buf.is_null() {
            pg_pfree(self_buf);
        }
        err_res
    }
}
