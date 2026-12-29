use crate::consts::{DATEOID, FLOAT8OID, INT2OID, INT4OID};
use crate::shared::exec_abi_vec::CSiftVec;
use core::ffi::{c_int, c_void};
use sift_agg_exec::win::carry::{WinCarryTable, win_carry_type_ok};
/// C-ABI mirror of `SiftWinCarrySpec` (`src/agg/par/ffi.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinCarrySpec {
    pub nvars: c_int,
    pub slot: *mut c_int,
    pub typid: *mut u32,
    pub max_bytes: u64,
}
pub use crate::win::partsort::CSiftAggBatch;
pub fn sift_rs_win_carry_type_ok(typid: u32, vec_type: u32) -> bool {
    win_carry_type_ok(typid, vec_type)
}
pub unsafe fn sift_rs_win_carry_create(spec: &CSiftWinCarrySpec) -> *mut c_void {
    let (col_slot, typid, max_bytes) = unsafe {
        let s = spec;
        let nvars = s.nvars as usize;
        let slots = if nvars == 0 {
            &[]
        } else {
            crate::guard::opt_slice(s.slot, nvars)
        };
        let tids = if nvars == 0 {
            &[]
        } else {
            crate::guard::opt_slice(s.typid, nvars)
        };
        (
            slots.iter().map(|&v| v as usize).collect(),
            tids.to_vec(),
            s.max_bytes,
        )
    };
    Box::into_raw(Box::new(WinCarryTable::new(col_slot, typid, max_bytes))).cast()
}
pub unsafe extern "C" fn sift_rs_win_carry_drop(p: *mut c_void) {
    if !p.is_null() {
        drop(unsafe { Box::from_raw(p.cast::<WinCarryTable>()) });
    }
}
#[inline]
fn datum_at(typid: u32, v: &CSiftVec, r: usize) -> usize {
    unsafe {
        match typid {
            INT2OID => {
                (core::ptr::read_unaligned(v.data.cast::<i32>().add(r)) as i16 as u16) as usize
            }
            INT4OID | DATEOID => {
                (core::ptr::read_unaligned(v.data.cast::<i32>().add(r)) as u32) as usize
            }
            FLOAT8OID => core::ptr::read_unaligned(v.data.cast::<f64>().add(r)).to_bits() as usize,
            _ => core::ptr::read_unaligned(v.data.cast::<i64>().add(r)) as usize,
        }
    }
}
pub unsafe fn sift_rs_win_carry_put(p: *mut WinCarryTable, b: *const CSiftAggBatch) {
    unsafe {
        let (c, n_rows, mask, tags, col_ptr) = {
            let c = &mut *p.cast::<WinCarryTable>();
            let batch = &*b;
            let n_rows = usize::from(batch.n);
            let words = n_rows.div_ceil(64);
            let mask = (!batch.mask.is_null()).then(|| crate::guard::opt_slice(batch.mask, words));
            let tags = if n_rows == 0 {
                &[]
            } else {
                crate::guard::opt_slice(batch.tag, n_rows)
            };
            (c, n_rows, mask, tags, batch.col)
        };
        let nvars = c.nvars();
        let mut row_vals = [0usize; 64];
        let mut row_nulls = [false; 64];
        let mut spill_vals = if nvars > 64 {
            vec![0usize; nvars]
        } else {
            Vec::new()
        };
        let mut spill_nulls = if nvars > 64 {
            vec![false; nvars]
        } else {
            Vec::new()
        };
        for r in 0..n_rows {
            if let Some(m) = mask
                && ((m[r >> 6] >> (r & 63)) & 1) == 0
            {
                continue;
            }
            if !c.ensure_room() {
                return;
            }
            let (vals_s, nulls_s) = if nvars <= 64 {
                (&mut row_vals[..nvars], &mut row_nulls[..nvars])
            } else {
                (spill_vals.as_mut_slice(), spill_nulls.as_mut_slice())
            };
            for i in 0..nvars {
                let v = &*col_ptr.add(c.col_slots()[i]);
                let valid = crate::common::vec_is_valid(v, r);
                nulls_s[i] = !valid;
                vals_s[i] = if valid {
                    datum_at(c.typids()[i], v, r)
                } else {
                    0
                };
            }
            c.insert_slot(tags[r], vals_s, nulls_s);
        }
    }
}
pub unsafe fn sift_rs_win_carry_take(
    p: *mut WinCarryTable,
    tag: u64,
    values: *mut usize,
    isnull: *mut bool,
) -> bool {
    if p.is_null() {
        return false;
    }
    let (c, vals, nulls) = unsafe {
        let c = &mut *p.cast::<WinCarryTable>();
        let nvars = c.nvars();
        (
            c,
            crate::guard::opt_slice_mut(values, nvars),
            crate::guard::opt_slice_mut(isnull, nvars),
        )
    };
    c.take(tag, vals, nulls)
}
