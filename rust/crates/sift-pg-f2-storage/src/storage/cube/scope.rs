use crate::c::sift_host_alloc;
use core::ffi::c_int;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_f2_cube::SIFT_SCOPE_MEAS_CAP;
pub use sift_f2_cube::router::SiftScopeRoutePart;
use sift_f2_cube::router::{
    intersect_pass, router_filter_spans, router_part_granules, router_part_ngranules,
    router_sparse, router_wants_granule, router_wants_part, wanted_named_parts,
};
use sift_f2_scope_store::chunk_planes::{ScopePlaneSpan as RsPlaneSpan, spans_valid};

/// C-ABI mirror of `ScopePlaneSpan` in `src/col/skip/skip.h` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopePlaneSpan {
    pub off: u32,
    pub nrec: u32,
    pub width: u32,
}
const _: () = assert!(core::mem::size_of::<ScopePlaneSpan>() == 12);

pub unsafe fn sift_scope_spans_valid(
    spans: *const ScopePlaneSpan,
    nspans: u32,
    rawlen: u64,
) -> bool {
    let n = nspans as usize;
    if n == 0 {
        return true;
    }
    if spans.is_null() {
        return false;
    }
    let c_spans = unsafe { sift_pg_base::guard::opt_slice(spans, n) };
    let r_spans: Vec<RsPlaneSpan> = c_spans
        .iter()
        .map(|s| RsPlaneSpan {
            off: s.off,
            nrec: s.nrec,
            width: s.width,
        })
        .collect();
    let _ = SIFT_SCOPE_MEAS_CAP;
    spans_valid(&r_spans, rawlen)
}

/// C-ABI mirror of `SiftScopeReadMask` in `src/col/f2/del/pend.h` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeReadMask {
    pub n: u32,
    pub want: *mut u64,
    pub kept: u64,
}
const _: () = assert!(core::mem::size_of::<SiftScopeReadMask>() == 24);

/// C-ABI mirror of `SiftScopeRouter` in `src/col/f2/cube/int.h` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeRouter {
    pub mask: SiftScopeReadMask,
    pub nparts: u32,
    pub parts_touched: u32,
    pub parts: *mut SiftScopeRoutePart,
}
const _: () = assert!(core::mem::size_of::<SiftScopeRouter>() == 40);

#[inline]
fn router_parts(r: &SiftScopeRouter) -> &[SiftScopeRoutePart] {
    unsafe { crate::guard::opt_slice(r.parts, r.nparts as usize) }
}

#[inline]
fn mask_words(m: &SiftScopeReadMask) -> &[u64] {
    let nw = (m.n as usize).div_ceil(64);
    unsafe { crate::guard::opt_slice(m.want, nw) }
}

pub unsafe extern "C" fn sift_scope_router_nparts(r: *const SiftScopeRouter) -> u32 {
    unsafe { r.as_ref() }.map_or(0, |rr| rr.parts_touched)
}

pub(crate) unsafe fn sift_scope_router_part_ngranules(
    r: *const SiftScopeRouter,
    part_gen: u64,
) -> u32 {
    let Some(rr) = (unsafe { r.as_ref() }) else {
        return 0;
    };
    router_part_ngranules(router_parts(rr), part_gen)
}

pub unsafe extern "C" fn sift_scope_router_equal(
    a: *const SiftScopeRouter,
    b: *const SiftScopeRouter,
) -> bool {
    unsafe {
        if ptr::eq(a, b) {
            return true;
        }
        let (Some(ar), Some(br)) = (a.as_ref(), b.as_ref()) else {
            return false;
        };
        if ar.mask.n != br.mask.n || ar.mask.kept != br.mask.kept || ar.nparts != br.nparts {
            return false;
        }
        mask_words(&ar.mask) == mask_words(&br.mask) && router_parts(ar) == router_parts(br)
    }
}

pub unsafe fn sift_scope_router_wants_part(r: *const SiftScopeRouter, part_gen: u64) -> bool {
    let Some(rr) = (unsafe { r.as_ref() }) else {
        return true;
    };
    router_wants_part(router_parts(rr), part_gen)
}

pub unsafe fn sift_scope_router_wants(
    r: *const SiftScopeRouter,
    part_gen: u64,
    granule: u32,
) -> bool {
    let Some(rr) = (unsafe { r.as_ref() }) else {
        return true;
    };
    router_wants_granule(
        rr.mask.n,
        mask_words(&rr.mask),
        router_parts(rr),
        part_gen,
        granule,
    )
}

pub(crate) unsafe fn sift_scope_router_filter_spans(
    r: *const SiftScopeRouter,
    part_gen: u64,
    spans: *mut [u32; 2],
    nspans: c_int,
) -> c_int {
    unsafe {
        if nspans <= 0 || spans.is_null() {
            return nspans.max(0);
        }
        let Some(rr) = r.as_ref() else {
            return nspans;
        };
        let sp = sift_pg_base::guard::opt_slice_mut(spans, nspans.max(0) as usize);
        router_filter_spans(
            rr.mask.n,
            mask_words(&rr.mask),
            router_parts(rr),
            part_gen,
            sp,
        ) as i32
    }
}

pub unsafe fn sift_scope_router_part_granules(
    r: *const SiftScopeRouter,
    part_gen: u64,
    ngranules: u32,
    out: *mut u32,
    max: u32,
) -> u32 {
    unsafe {
        let Some(rr) = r.as_ref() else {
            return u32::MAX;
        };
        let out_s = if max == 0 || out.is_null() {
            &mut [][..]
        } else {
            sift_pg_base::guard::opt_slice_mut(out, max as usize)
        };
        router_part_granules(
            mask_words(&rr.mask),
            router_parts(rr),
            part_gen,
            ngranules,
            out_s,
            max,
        )
    }
}

pub unsafe fn sift_scope_router_sparse(
    r: *const SiftScopeRouter,
    part_gen: u64,
    ngranules: u32,
) -> bool {
    let Some(rr) = (unsafe { r.as_ref() }) else {
        return ngranules <= 8;
    };
    router_sparse(mask_words(&rr.mask), router_parts(rr), part_gen, ngranules)
}

pub unsafe extern "C" fn sift_scope_router_intersect(
    a: *const SiftScopeRouter,
    b: *const SiftScopeRouter,
    cx: *mut HostMemCtx,
) -> *const SiftScopeRouter {
    unsafe {
        if a.is_null() {
            return b;
        }
        if b.is_null() || ptr::eq(a, b) {
            return a;
        }
        let (ar, br) = (&*a, &*b);
        let (wa, pa) = (mask_words(&ar.mask), router_parts(ar));
        let (wb, pb) = (mask_words(&br.mask), router_parts(br));
        let (nruns, ngrans) = intersect_pass((ar.mask.n, wa), pa, (br.mask.n, wb), pb, None);
        let mut eb = SiftErrBuf::default();
        let nwords = ((ngrans as usize).div_ceil(64)).max(1);
        let nparts_alloc = nruns.max(1);
        let out_ptr = sift_host_alloc(
            cx,
            ptr::null_mut(),
            core::mem::size_of::<SiftScopeRouter>(),
            0,
            true,
            &mut eb,
        )
        .cast::<SiftScopeRouter>();
        let want_ptr = sift_host_alloc(
            cx,
            ptr::null_mut(),
            nwords * core::mem::size_of::<u64>(),
            0,
            true,
            &mut eb,
        )
        .cast::<u64>();
        let parts_ptr = sift_host_alloc(
            cx,
            ptr::null_mut(),
            nparts_alloc * core::mem::size_of::<SiftScopeRoutePart>(),
            0,
            false,
            &mut eb,
        )
        .cast::<SiftScopeRoutePart>();
        if out_ptr.is_null() || want_ptr.is_null() || parts_ptr.is_null() {
            return ptr::null();
        }
        let (dst_words, dst_parts) = (
            sift_pg_base::guard::opt_slice_mut(want_ptr, nwords),
            sift_pg_base::guard::opt_slice_mut(parts_ptr, nruns),
        );
        let mut kept = 0u64;
        let _ = intersect_pass(
            (ar.mask.n, wa),
            pa,
            (br.mask.n, wb),
            pb,
            Some((dst_words, dst_parts, &mut kept)),
        );
        let wa_p = wanted_named_parts(pa);
        let wb_p = wanted_named_parts(pb);
        let ea = ar.parts_touched.saturating_sub(wa_p);
        let eb_p = br.parts_touched.saturating_sub(wb_p);
        let touched = wanted_named_parts(dst_parts) + ea.min(eb_p);
        *out_ptr = SiftScopeRouter {
            mask: SiftScopeReadMask {
                n: ngrans,
                want: want_ptr,
                kept,
            },
            nparts: nruns as u32,
            parts_touched: touched,
            parts: parts_ptr,
        };
        out_ptr
    }
}
