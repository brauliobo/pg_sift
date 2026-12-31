use crate::f2::storage::granule::part::write_abi::{FROZEN_XID, xid_is_normal};
use crate::f2::storage::l0::uniq::CL0HeapRef;
use core::ffi::{c_int, c_void};
use sift_abi::xid::xid_precedes;
use sift_abi::{HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
const SIFT_XSTAT_NOT_SEEN: c_int = 2;
use crate::f2::storage::abi::consts::XACT_ABORTED;
/// C-ABI mirror of `SiftHrefVis` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CHrefVis {
    pub ctx: *mut c_void,
    pub xid_status: unsafe extern "C" fn(*mut c_void, u32) -> c_int,
    pub pend_deleted: Option<unsafe extern "C" fn(*mut c_void, *const CL0HeapRef) -> bool>,
}
/// C-ABI mirror of `SiftHrefTuple` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CHrefTuple {
    pub frozen: bool,
    pub _pad: [u8; 3],
    pub cmin: u32,
}
/// C-ABI mirror of `SiftHrefHeap` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CHrefHeap {
    pub ctx: *mut c_void,
    pub fetch: unsafe extern "C" fn(*mut c_void, *const CL0HeapRef, *mut CHrefTuple) -> bool,
    pub is_current: unsafe extern "C" fn(*mut c_void, u32) -> bool,
    pub hit: unsafe extern "C" fn(*mut c_void, *const CL0HeapRef, u32, u32),
}
use super::href::sift_r3_l0h_request_flush_try;
pub use crate::f2::storage::l0::ops::pg::slab::{
    sift_r3_l0h_heap_fetch_try, sift_r3_l0h_heap_hit_try, sift_r3_l0h_href_io_init, sift_r3_l0h_href_rows_try,
    sift_r3_l0h_rel_has_index, sift_r3_l0h_vis_pend_del_try, sift_r3_l0h_vis_xid_status_try,
};
#[inline]
fn ref_addr(r: &CL0HeapRef) -> u64 {
    r.ctid.to_u64()
}
#[inline]
fn ref_blk(r: &CL0HeapRef) -> u32 {
    ((r.ctid.bi_hi as u32) << 16) | (r.ctid.bi_lo as u32)
}
pub fn sift_href_sort_dedup(refs: &mut [CL0HeapRef]) -> u32 {
    let slice = refs;
    sift_host::sort::sort_unstable_by(&mut slice[..], &mut |a, b| {
        let ax = ref_addr(a);
        let ay = ref_addr(b);
        if ax != ay {
            ax.cmp(&ay)
        } else if a.xmin == b.xmin {
            core::cmp::Ordering::Equal
        } else if xid_precedes(a.xmin, b.xmin) {
            core::cmp::Ordering::Less
        } else {
            core::cmp::Ordering::Greater
        }
    });
    let mut k = 0usize;
    for i in 0..slice.len() {
        if k == 0 || ref_addr(&slice[k - 1]) != ref_addr(&slice[i]) {
            slice[k] = slice[i];
            k += 1;
        }
    }
    k as u32
}
pub unsafe fn sift_href_unique_blocks(refs: *const CL0HeapRef, n: u32, out: *mut u32) -> u32 {
    unsafe {
        let mut k = 0usize;
        for i in 0..n as usize {
            let b = ref_blk(&*refs.add(i));
            if k == 0 || *out.add(k - 1) != b {
                *out.add(k) = b;
                k += 1;
            }
        }
        k as u32
    }
}
pub(crate) fn href_prefilter_direct<Fx, Fp>(
    refs: &mut [CL0HeapRef],
    drop_unseen: bool,
    mut xid_status: Fx,
    mut pend_deleted: Fp,
) -> Result<u32, SiftError>
where
    Fx: FnMut(u32) -> Result<c_int, SiftError>,
    Fp: FnMut(&CL0HeapRef) -> Result<bool, SiftError>,
{
    let mut k = 0usize;
    for i in 0..refs.len() {
        let r = refs[i];
        let mut keep = true;
        if xid_is_normal(r.xmin) {
            let st = xid_status(r.xmin)?;
            keep = st != XACT_ABORTED && !(drop_unseen && st == SIFT_XSTAT_NOT_SEEN);
        }
        if keep && pend_deleted(&r)? {
            keep = false;
        }
        if keep {
            refs[k] = r;
            k += 1;
        }
    }
    Ok(k as u32)
}
pub(crate) fn href_resolve_direct<Ff, Fc, Fh>(
    refs: &[CL0HeapRef],
    mut fetch: Ff,
    mut is_current: Fc,
    mut hit: Fh,
) -> Result<u32, SiftError>
where
    Ff: FnMut(&CL0HeapRef) -> Result<Option<CHrefTuple>, SiftError>,
    Fc: FnMut(u32) -> bool,
    Fh: FnMut(&CL0HeapRef, u32, u32) -> Result<(), SiftError>,
{
    let mut hits = 0u32;
    for r in refs {
        let Some(t) = fetch(r)? else {
            continue;
        };
        let xmin = r.xmin;
        let cmin = if is_current(xmin) { t.cmin } else { 0 };
        hit(r, if t.frozen { FROZEN_XID } else { xmin }, cmin)?;
        hits += 1;
    }
    Ok(hits)
}
pub unsafe fn sift_href_prefilter(p_0: *mut CL0HeapRef, p_1: u32, p_2: &CHrefVis, p_3: bool) -> u32 {
    unsafe { pg_global::result_out(0, |out| sift_r3_href_prefilter(p_0, p_1, p_2, p_3, out)) }
}
pub unsafe fn sift_r3_href_prefilter(
    refs: *mut CL0HeapRef,
    n: u32,
    vis: *const CHrefVis,
    drop_unseen: bool,
    out: *mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let v = &*vis;
        let slice = sift_pg_base::guard::opt_slice_mut(refs, n as usize);
        let k = href_prefilter_direct(
            slice,
            drop_unseen,
            |xmin| {
                let mut st = 0;
                sift_r3_l0h_vis_xid_status_try(vis, xmin, &mut st)?;
                Ok(st)
            },
            |r| {
                if v.pend_deleted.is_none() {
                    return Ok(false);
                }
                let mut del = false;
                sift_r3_l0h_vis_pend_del_try(vis, r, &mut del)?;
                Ok(del)
            },
        )?;
        *out = k;
        Ok(())
    }
}
pub unsafe fn sift_r3_href_resolve(
    refs: *const CL0HeapRef,
    n: u32,
    heap: &CHrefHeap,
    out: &mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let slice = if n == 0 || refs.is_null() { &[] } else { sift_pg_base::guard::opt_slice(refs, n as usize) };
        *out = href_resolve_direct(
            slice,
            |r| {
                let (mut t, mut ok) = (CHrefTuple::default(), false);
                sift_r3_l0h_heap_fetch_try(heap, r, &mut t, &mut ok)?;
                Ok(if ok { Some(t) } else { None })
            },
            |xmin| (heap.is_current)(heap.ctx, xmin),
            |r, xmin, cmin| sift_r3_l0h_heap_hit_try(heap, r, xmin, cmin),
        )?;
        Ok(())
    }
}
pub unsafe fn sift_r3_href_rows(
    index: *mut HostRel,
    snap: *mut HostSnap,
    px: *const c_void,
    refs: *mut CL0HeapRef,
    n: u32,
    rb: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    want_cols: *const bool,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::guard::call_host(|__err| {
            sift_r3_l0h_href_rows_try(index, snap, px, refs, n, rb, want_cols, __err)
        })
    }
}
pub unsafe fn sift_r3_l0_slab_request_flush_ex(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    wake_backoff: bool,
) -> Result<(), SiftError> {
    unsafe { sift_r3_l0h_request_flush_try(rel, part_id, key_lo, wake_backoff) }
}
