//! Distinct, tournament, SIMD, and ordered-set helpers ported from `postgres/ast/node.c`.
use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::Ordering;
use sift_pg_sys::pg;

const AGGKIND_ORDERED_SET: i8 = b'o' as i8;
const AGGKIND_HYPOTHETICAL: i8 = b'h' as i8;

const RES_FRONTIER: c_int = 51;
const RES_PUSH: c_int = 46;
const RES_TOKENS: c_int = 47;
const RES_ADD: c_int = 55;
const RES_WINNERS: c_int = 48;
const PHASE_AGG_TOPN_F2_EXPAND: c_int = 11;

unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_du_stats: u8;
    static sift_vtbl_runtime_crt: [*const c_void; 64];
}

#[inline]
unsafe fn progress_value(id: c_int, value: u64) {
    unsafe {
        let f: unsafe extern "C" fn(c_int, u64) = core::mem::transmute(sift_vtbl_runtime_crt[46]);
        f(id, value);
    }
}

#[inline]
unsafe fn progress_pass(phase: c_int) {
    unsafe {
        let f: unsafe extern "C" fn(c_int) = core::mem::transmute(sift_vtbl_runtime_crt[44]);
        f(phase);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_du_counters() -> *mut c_void {
    #[cfg(feature = "testing")]
    {
        (&raw mut sift_du_stats).cast()
    }
    #[cfg(not(feature = "testing"))]
    {
        core::ptr::null_mut()
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_active_simd() -> c_int {
    sift_pg_base::cpu::sift_cpu.active.load(Ordering::Relaxed)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_distinct_varlena(
    d: pg::Datum,
    trim: bool,
    data: *mut *mut c_void,
    copy: *mut *mut c_void,
) -> u32 {
    unsafe {
        let raw = d as *mut pg::varlena;
        let v = pg::pg_detoast_datum_packed(raw);
        let b = v.cast::<u8>();
        let (ptr, len) = if (*b & 0x01) != 0 {
            (b.add(1), ((*b >> 1) as c_int) - 1)
        } else {
            let sz = (u32::from_ne_bytes(b.cast::<[u8; 4]>().read()) >> 2) as c_int;
            (b.add(4), sz - 4)
        };
        *data = ptr.cast();
        *copy = if v != raw { v.cast() } else { core::ptr::null_mut() };
        if trim { pg::bpchartruelen(ptr.cast::<c_char>(), len) as u32 } else { len as u32 }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_distinct_wire(d: pg::Datum, data: *mut *mut c_void, len: *mut u32) -> *mut c_void {
    unsafe {
        let out_d = pg::DirectFunctionCall1Coll(Some(pg::numeric_send), 0, d);
        let wire = pg::pg_detoast_datum(out_d as *mut pg::varlena);
        let body = wire.cast::<u8>().add(4);
        core::ptr::write_bytes(body.add(6), 0, 2);
        let total = u32::from_ne_bytes(wire.cast::<[u8; 4]>().read()) >> 2;
        *data = body.cast();
        *len = total - 4;
        wire.cast()
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_distinct_decimal(d: pg::Datum, text: *mut *mut c_char) -> c_int {
    unsafe {
        let num = pg::pg_detoast_datum(d as *mut pg::varlena).cast();
        if pg::numeric_is_nan(num) {
            return 1;
        }
        if pg::numeric_is_inf(num) {
            let zero = pg::int64_to_numeric(0) as pg::Datum;
            let lt = pg::DirectFunctionCall2Coll(Some(pg::numeric_lt), 0, d, zero);
            return if lt != 0 { 3 } else { 2 };
        }
        let out_d = pg::DirectFunctionCall1Coll(Some(pg::numeric_out), 0, d);
        *text = out_d as *mut c_char;
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_tourn_note_frontier() {
    unsafe { progress_value(RES_FRONTIER, 1) };
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_tourn_note_push() {
    unsafe { progress_value(RES_PUSH, 1) };
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_tourn_note_tokens(count: u64) {
    unsafe { progress_value(RES_TOKENS, count) };
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_tourn_note_add() {
    unsafe { progress_value(RES_ADD, 1) };
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_tourn_note_winners(count: u64) {
    unsafe { progress_value(RES_WINNERS, count) };
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_tourn_note_finish(tokens: u64, winners: u64) {
    unsafe {
        progress_value(RES_TOKENS, tokens);
        progress_value(RES_WINNERS, winners);
        progress_pass(PHASE_AGG_TOPN_F2_EXPAND);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ordered_eligible(ar: *const pg::Aggref) -> bool {
    unsafe {
        let a = &*ar;
        let ord_len = if a.aggorder.is_null() { 0 } else { (*a.aggorder).length };
        let arg_len = if a.args.is_null() { 0 } else { (*a.args).length };
        if a.aggkind == AGGKIND_HYPOTHETICAL {
            if ord_len != arg_len {
                return false;
            }
        } else if a.aggkind != AGGKIND_ORDERED_SET || ord_len != 1 || arg_len != 1 {
            return false;
        }
        if !a.aggorder.is_null() {
            let cells = (*a.aggorder).elements;
            for i in 0..(ord_len as usize) {
                let sc = (*cells.add(i)).ptr_value.cast::<pg::SortGroupClause>();
                if (*sc).sortop == 0 {
                    return false;
                }
            }
        }
        true
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ordered_hypothetical(agg: *const u8) -> bool {
    unsafe { *agg.add(189) != 0 }
}
