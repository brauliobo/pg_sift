use crate::c::sift_host_free;
use crate::distinct::exact::{
    CSiftDistinctFullStats, DIST_MIN_BUDGET, DIST_NO_PART, DIST_PACK_MAX, DIST_RESET_CAP,
    RsDistinct, SIFT_DIST_CACHE_BYTES, dist_group_bytes, dist_unpack,
};
use crate::host::sift_rs_bsort_next_raw;
use crate::host::{sift_bsort_end, sift_bsort_spilled_bytes};
use crate::par::distinct::CSiftDistCache;
use crate::shared::plan::order_bsort::CSiftBlockSort;
use crate::spill::set::{SpillSetGetArgs, sift_rs_spill_drop, spill_get};
use core::ffi::{c_int, c_void};
use core::{ptr, slice};
use sift_abi::HostMemCtx;
#[derive(Debug)]
pub struct SpillReadBuf {
    pub ptr: *mut u8,
    pub cap: u32,
}
impl SpillReadBuf {
    pub fn new() -> Self {
        Self {
            ptr: ptr::null_mut(),
            cap: 0,
        }
    }
    pub unsafe fn next_rec(
        &mut self,
        spill: *mut c_void,
        part: u32,
    ) -> Result<Option<(u64, &[u8])>, sift_host::SiftError> {
        unsafe {
            let (mut tag, mut len, mut found, mut _ci) = (0u64, 0u32, false, false);
            spill_get(SpillSetGetArgs {
                p: spill,
                part,
                tag_out: &mut tag,
                buf_io: &mut self.ptr,
                cap_io: &mut self.cap,
                len_out: &mut len,
                found_out: &mut found,
                check_int: &mut _ci,
            })?;
            if !found {
                return Ok(None);
            }
            Ok(Some((tag, slice::from_raw_parts(self.ptr, len as usize))))
        }
    }
}
impl Drop for SpillReadBuf {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { sift_host_free(self.ptr) };
        }
    }
}
#[derive(Debug)]
pub struct BsortGuard(pub *mut CSiftBlockSort);
impl BsortGuard {
    pub unsafe fn next_raw<'a>(&self) -> Result<Option<&'a [u8]>, sift_host::SiftError> {
        unsafe {
            let (mut rptr, mut rlen, mut has_row) = (ptr::null(), 0u32, false);
            sift_pg_base::host_result!(sift_rs_bsort_next_raw(
                self.0,
                &mut rptr,
                &mut rlen,
                &mut has_row
            ))?;
            if !has_row {
                return Ok(None);
            }
            Ok(Some(slice::from_raw_parts(rptr, rlen as usize)))
        }
    }
    pub unsafe fn spilled_bytes(&self) -> u64 {
        unsafe { sift_bsort_spilled_bytes(self.0) }
    }
}
impl Drop for BsortGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { sift_bsort_end(self.0) };
        }
    }
}
pub fn sift_rs_distinct_create(cx: *mut HostMemCtx, budget: u64, has_emit: bool) -> *mut c_void {
    Box::into_raw(Box::new(RsDistinct::new(cx, 0, budget, has_emit))).cast()
}
pub unsafe extern "C" fn sift_rs_distinct_drop(p: *mut c_void) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p.cast::<RsDistinct>()) });
    }
}
pub unsafe extern "C" fn sift_rs_distinct_drop_mem(p: *mut c_void) {
    unsafe {
        if !p.is_null() {
            let mut d = Box::from_raw(p.cast::<RsDistinct>());
            if !d.spill.is_null() {
                crate::spill::set::sift_rs_spill_drop_mem(d.spill);
                d.spill = ptr::null_mut();
            }
            drop(d);
        }
    }
}
pub unsafe fn sift_rs_distinct_set_budget(p: *mut c_void, budget: u64) {
    unsafe { (*p.cast::<RsDistinct>()).budget = budget.max(DIST_MIN_BUDGET) };
}
pub unsafe fn sift_rs_distinct_visit_values(
    p: *mut c_void,
    slots: *const u64,
    nwords: u32,
    has_visit: bool,
) {
    unsafe {
        let d = &mut *p.cast::<RsDistinct>();
        d.value_slots.clear();
        if !slots.is_null() && nwords > 0 {
            d.value_slots
                .extend_from_slice(slice::from_raw_parts(slots, nwords as usize));
        }
        d.has_value_visit = has_visit;
    }
}
pub(crate) unsafe fn distinct_add(
    p: *mut c_void,
    slot: u32,
    key: *const u8,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let d = &mut *p.cast::<RsDistinct>();
        let bytes = if len > 0 {
            slice::from_raw_parts(key, len as usize)
        } else {
            &[]
        };
        d.add_key(slot, bytes)
    }
}
pub unsafe fn sift_rs_distinct_reset(p: *mut c_void) {
    unsafe {
        let d = &mut *p.cast::<RsDistinct>();
        if !d.spill.is_null() {
            sift_rs_spill_drop(d.spill);
            d.spill = ptr::null_mut();
        }
        d.resident = DIST_NO_PART;
        for c in &mut d.cache {
            *c = CSiftDistCache {
                hash: 0,
                tag: 0,
                len1: 0,
                bytes: [0; SIFT_DIST_CACHE_BYTES],
            };
        }
        d.finished = false;
        if d.tab.len() > DIST_RESET_CAP {
            d.tab = Vec::new();
        } else {
            d.tab.fill(None);
        }
        d.nent = 0;
        if d.arena.capacity() > DIST_RESET_CAP * 32 {
            d.arena = Vec::new();
        } else {
            d.arena.clear();
        }
        d.count.fill(0);
        d.st = CSiftDistinctFullStats::default();
    }
}
pub(crate) unsafe fn distinct_finish<FG, FV>(
    p: *mut c_void,
    on_group: &mut FG,
    on_value: &mut FV,
) -> Result<(), sift_host::SiftError>
where
    FG: FnMut(u32, &[u8], u64) -> Result<(), sift_host::SiftError>,
    FV: FnMut(u32, &[u8]) -> Result<(), sift_host::SiftError>,
{
    let d = unsafe { &mut *p.cast::<RsDistinct>() };
    d.finish_all(on_group, on_value)
}
pub unsafe fn sift_rs_distinct_count(p: *const c_void, slot: u32) -> u64 {
    let d = unsafe { &*p.cast::<RsDistinct>() };
    d.count.get(slot as usize).copied().unwrap_or(0)
}
pub unsafe fn sift_rs_distinct_bytes(p: *const c_void) -> u64 {
    unsafe { (*p.cast::<RsDistinct>()).bytes_used() }
}
pub unsafe fn sift_rs_distinct_stats(p: *const c_void) -> *const CSiftDistinctFullStats {
    unsafe { &(*p.cast::<RsDistinct>()).st }
}
pub unsafe extern "C" fn dist_packed_cmp(
    a: *const u8,
    alen: u32,
    _ak0: u64,
    b: *const u8,
    blen: u32,
    _bk0: u64,
    arg: *mut c_void,
) -> c_int {
    let (d, sa, sb) = unsafe {
        (
            &*arg.cast::<RsDistinct>(),
            slice::from_raw_parts(a, alen as usize),
            slice::from_raw_parts(b, blen as usize),
        )
    };
    let mut ua = [0u8; DIST_PACK_MAX];
    let mut ub = [0u8; DIST_PACK_MAX];
    let ka = dist_unpack(sa, &mut ua);
    let kb = dist_unpack(sb, &mut ub);
    if d.key_set.is_null() {
        return ka.cmp(kb) as i32;
    }
    let c = ka[..4].cmp(&kb[..4]);
    if c != core::cmp::Ordering::Equal {
        return c as i32;
    }
    let gla = if d.has_emit {
        dist_group_bytes(&ka[4..])
    } else {
        0
    };
    let glb = if d.has_emit {
        dist_group_bytes(&kb[4..])
    } else {
        0
    };
    let ha = d.group_hash_of(&ka[4..4 + gla]);
    let hb = d.group_hash_of(&kb[4..4 + glb]);
    if ha != hb {
        return if ha < hb { -1 } else { 1 };
    }
    let va = &ka[4 + gla..];
    let vb = &kb[4 + glb..];
    let vc = va.cmp(vb);
    if vc != core::cmp::Ordering::Equal {
        return vc as i32;
    }
    ka[4..4 + gla].cmp(&kb[4..4 + glb]) as i32
}
