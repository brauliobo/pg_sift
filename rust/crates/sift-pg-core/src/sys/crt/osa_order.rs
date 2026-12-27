use super::host_cb::{PgHost, PgOpCb};
use core::ffi::{c_int, c_void};
use sift_col_am::osa::{
    ModeHost, ModeTable, OsaShipState, mode_canonical_f8, mode_type_countable,
    osa_lerp as osa_lerp_impl, osa_prop as osa_prop_impl,
};
use sift_host::SiftError;
/* ---- 1. agg/osa/mode.c ---- */
const OSA_MODE_HASH: u32 = 1;
const OSA_MODE_EQ: u32 = 2;
const OSA_MODE_COPY: u32 = 3;
const OSA_MODE_MEM: u32 = 4;
const OSA_MODE_CMP: u32 = 5;
const OSA_MODE_INTR: u32 = 6;
const OSA_MODE_SPILL: u32 = 7;
const OSA_MODE_KEEP: u32 = 8;
struct CModeHost(PgHost);
impl ModeHost for CModeHost {
    fn pair_hash(&mut self, sid: u32, value: u64) -> Result<u32, SiftError> {
        Ok(self.0.call(OSA_MODE_HASH, u64::from(sid), value, 0)? as u32)
    }
    fn same_value(&mut self, a: u64, b: u64) -> Result<bool, SiftError> {
        self.0.call_bool(OSA_MODE_EQ, a, b, 0)
    }
    fn copy_value(&mut self, value: u64) -> Result<u64, SiftError> {
        self.0.call(OSA_MODE_COPY, value, 0, 0)
    }
    fn cx_mem_bytes(&mut self) -> Result<u64, SiftError> {
        self.0.call(OSA_MODE_MEM, 0, 0, 0)
    }
    fn cmp_value(&mut self, a: u64, b: u64) -> Result<i32, SiftError> {
        Ok(self.0.call_i64(OSA_MODE_CMP, a, b, 0)? as i32)
    }
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        let _ = self.0.call(OSA_MODE_INTR, 0, 0, 0)?;
        Ok(())
    }
    fn spill_entry(&mut self, sid: u32, value: u64, count: i64) -> Result<(), SiftError> {
        let _ = self.0.call(OSA_MODE_SPILL, u64::from(sid), value, count)?;
        Ok(())
    }
    fn keep_result(&mut self, sid: u32, value: u64) -> Result<(), SiftError> {
        let _ = self.0.call(OSA_MODE_KEEP, u64::from(sid), value, 0)?;
        Ok(())
    }
}
pub fn osa_mode_countable(
    typid: u32,
    collid: u32,
    coll_deterministic: bool,
    sortop: u32,
    lt_opr: u32,
    gt_opr: u32,
) -> bool {
    mode_type_countable(typid, collid, coll_deterministic, sortop, lt_opr, gt_opr)
}
pub fn osa_mode_canonical_f8(bits: u64) -> u64 {
    mode_canonical_f8(bits)
}
pub fn osa_mode_new_inner(mem_kb: c_int) -> *mut c_void {
    Box::into_raw(Box::new(ModeTable::new(mem_kb))).cast::<c_void>()
}
pub unsafe fn osa_mode_drop_inner(ptr: *mut c_void) {
    if !ptr.is_null() {
        let _ = unsafe { Box::from_raw(ptr.cast::<ModeTable>()) };
    }
}
pub unsafe fn osa_mode_count_run(
    tbl: *mut c_void,
    ctx: *mut c_void,
    cb: PgOpCb,
    sid: u32,
    value: u64,
    count: i64,
    kept_out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let t = (tbl.cast::<ModeTable>().as_mut()).ok_or_else(|| SiftError::InvalidParam {
            msg: "null ModeTable".into(),
        })?;
        let mut host = CModeHost(PgHost::new(ctx, cb));
        let kept = t.count_pair(&mut host, sid, value, count)?;
        if let Some(p) = kept_out.as_mut() {
            *p = kept;
        }
        Ok(())
    }
}
pub unsafe fn osa_mode_spill_run(
    tbl: *mut c_void,
    ctx: *mut c_void,
    cb: PgOpCb,
) -> Result<(), SiftError> {
    let t = unsafe { tbl.cast::<ModeTable>().as_ref() }.ok_or_else(|| SiftError::InvalidParam {
        msg: "null ModeTable".into(),
    })?;
    let mut host = CModeHost(PgHost::new(ctx, cb));
    t.spill(&mut host)
}
pub unsafe fn osa_mode_finish_run(
    tbl: *mut c_void,
    ctx: *mut c_void,
    cb: PgOpCb,
    nsid: u32,
) -> Result<(), SiftError> {
    let t = unsafe { tbl.cast::<ModeTable>().as_ref() }.ok_or_else(|| SiftError::InvalidParam {
        msg: "null ModeTable".into(),
    })?;
    let mut host = CModeHost(PgHost::new(ctx, cb));
    t.finish(&mut host, nsid)
}
/* ---- 2. agg/osa/ship.c ---- */
pub unsafe fn osa_ship_note_pair_inner(st: *mut c_void, sid: u32, need_tell_out: *mut bool) {
    unsafe {
        if let Some(s) = st.cast::<OsaShipState>().as_mut() {
            let need = s.note_pair_start(sid);
            if let Some(p) = need_tell_out.as_mut() {
                *p = need;
            }
        }
    }
}
pub unsafe fn osa_ship_pos_get_inner(
    st: *const c_void,
    sid: u32,
    file_out: *mut c_int,
    off_out: *mut i64,
    left_out: *mut u64,
) -> bool {
    unsafe {
        let Some(s) = st.cast::<OsaShipState>().as_ref() else {
            return false;
        };
        let (file, off, left) = s.get_pos(sid);
        {
            if let Some(p) = file_out.as_mut() {
                *p = file;
            }
            if let Some(p) = off_out.as_mut() {
                *p = off;
            }
            if let Some(p) = left_out.as_mut() {
                *p = left;
            }
        }
        left > 0
    }
}
pub unsafe fn osa_ship_pos_set_inner(
    st: *mut c_void,
    sid: u32,
    file: c_int,
    off: i64,
    left: u64,
    update_left: bool,
) {
    if let Some(s) = unsafe { st.cast::<OsaShipState>().as_mut() } {
        s.set_pos(sid, file, off, update_left.then_some(left));
    }
}
pub fn osa_ship_new_inner(nsid: u32) -> *mut c_void {
    Box::into_raw(Box::new(OsaShipState::new(nsid))).cast::<c_void>()
}
pub unsafe fn osa_ship_drop_inner(ptr: *mut c_void) {
    if !ptr.is_null() {
        let _ = unsafe { Box::from_raw(ptr.cast::<OsaShipState>()) };
    }
}
pub unsafe fn osa_ship_take_hdr_inner(
    tail: *const u8,
    dst_v1_io: *mut u64,
    nsid_io: *mut u32,
    sid_out: *mut u32,
) -> u32 {
    unsafe {
        let hdr = core::slice::from_raw_parts(tail, 4);
        let npairs = u32::from_ne_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        {
            let mut v1 = dst_v1_io.as_ref().copied().unwrap_or(0);
            let mut nsid = nsid_io.as_ref().copied().unwrap_or(0);
            if npairs > 0 && v1 == 0 {
                nsid = nsid.wrapping_add(1);
                v1 = u64::from(nsid);
            }
            if let Some(p) = dst_v1_io.as_mut() {
                *p = v1;
            }
            if let Some(p) = nsid_io.as_mut() {
                *p = nsid;
            }
            if let Some(p) = sid_out.as_mut() {
                *p = v1.saturating_sub(1) as u32;
            }
        }
        npairs
    }
}
/* ---- 3. agg/osa/round.h ---- */
pub extern "C" fn osa_prop(frac: f64, n: i64, first: i64, fused: bool) -> f64 {
    osa_prop_impl(frac, n, first, fused)
}
pub extern "C" fn osa_lerp(lo: f64, hi: f64, prop: f64, fused: bool) -> f64 {
    osa_lerp_impl(lo, hi, prop, fused)
}
/* ---- 4. agg/group/order.c ---- */
