use crate::f2::storage::common::{corrupt_err, scope_free};
use crate::f2::storage::granule::part::write_abi::{FROZEN_XID, xid_is_normal, xid_precedes};
use crate::f2::storage::l0::ops::href::href_chain_read_impl;
use crate::f2::storage::l0::ops::{
    INVALID_BLOCK_NUMBER, SIFT_L0_DIR_HEAPREF, SIFT_L0_SLAB_HEAPREF, sift_r3_l0_dir_rows,
    sift_r3_l0_hot_is_dir_try,
};
use crate::f2::storage::l0::uniq::CL0HeapRef;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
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
use super::href::{sift_r3_l0h_request_flush_try, sift_r3_l0h_slab_is_href_try};
pub(crate) unsafe fn sift_r3_l0h_chain_rows_try(
    rel: *mut HostRel,
    part_id: u64,
    tail: u32,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::guard::call_host(|err| {
            let mut buf = sift_abi::HostBuf::INVALID;
            sift_pg_base::try_status!(crate::c::sift_host_buf_read(
                rel,
                tail,
                sift_abi::SIFT_BUF_LOCK_SHARE,
                &mut buf,
                err,
            ));
            let st_exp = crate::f2::storage::part::base::format_abi::sift_r3_pf_page_expect_try(
                rel,
                buf.page.cast(),
                tail,
                crate::f2::storage::l0::ops::SIFT_PT_L0_SLAB,
                0,
                part_id as u32,
                err,
            );
            if st_exp == SiftStatus::Ok {
                {
                    let page = &*buf.page.cast::<[u8; sift_abi::SIFT_RS_BLCKSZ]>();
                    let hdr = sift_f2_l0::l0_wire::L0SlabPageHeader::decode(&page[24..])
                        .unwrap_or_default();
                    *out = hdr.chain_rows;
                }
            }
            crate::c::sift_host_buf_release(&mut buf);
            st_exp
        })
    }
}
pub use crate::f2::storage::l0::ops::pg::slab::{
    sift_r3_l0h_heap_fetch_try, sift_r3_l0h_heap_hit_try, sift_r3_l0h_href_io_init,
    sift_r3_l0h_href_rows_try, sift_r3_l0h_href_stage_values_try, sift_r3_l0h_rel_has_index,
    sift_r3_l0h_vis_pend_del_try, sift_r3_l0h_vis_xid_status_try,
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
pub unsafe fn sift_href_prefilter(
    p_0: *mut CL0HeapRef,
    p_1: u32,
    p_2: &CHrefVis,
    p_3: bool,
) -> u32 {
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
        let slice = if n == 0 || refs.is_null() {
            &[]
        } else {
            core::slice::from_raw_parts(refs, n as usize)
        };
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
fn read_chain_impl(
    rel: *mut HostRel,
    part_id: u64,
    tail: u32,
    n: &mut u32,
    pages: *mut *mut u32,
    npages: *mut u32,
) -> Result<*mut CL0HeapRef, SiftError> {
    unsafe {
        let mut hbuf = [0u64; 80]; // sizeof(SiftHrefIo) == 632 <= 640
        sift_r3_l0h_href_io_init(hbuf.as_mut_ptr().cast(), rel, part_id as u32);
        let io_ptr = hbuf.as_ptr().byte_add(552).cast();
        let (mut why, mut bad) = (ptr::null(), INVALID_BLOCK_NUMBER);
        let refs = href_chain_read_impl(io_ptr, tail, n, pages, npages, &mut why, &mut bad)?;
        if refs.is_null() {
            let msg = if !why.is_null() {
                CStr::from_ptr(why).to_string_lossy()
            } else {
                "unknown".into()
            };
            return Err(corrupt_err(format!(
                "Block {bad}: the slab of partition {} is damaged: {msg}.",
                part_id as u32
            )));
        }
        Ok(refs)
    }
}
pub fn sift_r3_l0_href_refs(
    rel: *mut HostRel,
    part_id: u64,
    tail: u32,
    n: &mut u32,
    out: &mut *mut CL0HeapRef,
) -> Result<(), sift_host::SiftError> {
    *out = read_chain_impl(rel, part_id, tail, n, ptr::null_mut(), ptr::null_mut())?;
    Ok(())
}
pub unsafe fn sift_r3_l0_slab_is_href(
    rel: *mut HostRel,
    _part_id: u64,
    blk: u32,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_base::host_result!(sift_r3_l0h_slab_is_href_try(rel, blk, out)) }?;
    let _ = (SIFT_L0_DIR_HEAPREF, SIFT_L0_SLAB_HEAPREF);
    Ok(())
}
pub unsafe fn sift_r3_l0_href_chain_rows(
    rel: *mut HostRel,
    part_id: u64,
    tail: u32,
    out: &mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let _eb = SiftErrBuf::default();
        let mut is_dir = false;
        sift_r3_l0_hot_is_dir_try(rel, tail, &mut is_dir)?;
        if is_dir {
            let mut rows = 0u64;
            sift_r3_l0_dir_rows(rel, part_id, tail, &mut rows)?;
            *out = rows as u32;
            return Ok(());
        }
        sift_r3_l0h_chain_rows_try(rel, part_id, tail, out)?;
        Ok(())
    }
}

pub unsafe fn sift_r3_l0_href_read(
    rel: *mut HostRel,
    part_id: u64,
    tail: u32,
    rb: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    snap: *mut HostSnap,
    want_cols: *const bool,
    pages: *mut *mut u32,
    npages: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        if !sift_r3_l0h_rel_has_index(rel) {
            return Err(corrupt_err(format!(
                "Block {tail}: the slab of partition {} is marked as references to a heap, which a table does not have.",
                part_id as u32
            )));
        }
        let (mut n, mut np) = (0u32, 0u32);
        let refs = read_chain_impl(rel, part_id, tail, &mut n, pages, &mut np)?;
        sift_pg_base::guard::write_opt(npages, np as i32);
        let mut eb = SiftErrBuf::default();
        let rc = sift_r3_l0h_href_rows_try(rel, snap, ptr::null(), refs, n, rb, want_cols, &mut eb);
        scope_free(refs);
        sift_pg_base::pg::error::check_status(rc, &eb)?;
        Ok(())
    }
}
pub unsafe fn sift_r3_l0_slab_request_flush_ex(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    wake_backoff: bool,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_r3_l0h_request_flush_try(
            rel,
            part_id,
            key_lo,
            wake_backoff
        ))
    }?;
    Ok(())
}
