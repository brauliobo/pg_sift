use crate::par::derive::CSiftStrRef;
use crate::par::distinct::{
    CSiftParDistinct, CSiftParDistinctRow, DistScan, EachRowFn, EachValueFn, SIFT_KEY_HEAD, SIFT_PAR_DISTINCT_MM_MAX,
    dist_mm_offer, dist_pay_last, dist_pay_mm, keytab_at, keytab_key, keytab_pay, rec_bytes,
};
use crate::par::distinct_p2::CSiftDuPair;
use crate::par::keytab::CSiftTabKey;
use crate::par::radix_out::SIFT_RADIX_PARTS;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::zero::FromZeros;
unsafe fn row_add(
    d: &CSiftParDistinct,
    row: &mut CSiftParDistinctRow,
    mm: &mut [u64; 3 * SIFT_PAR_DISTINCT_MM_MAX],
    pay: *const u64,
) {
    unsafe {
        let pay = crate::guard::opt_slice(pay, dist_pay_last(d) + 1);
        row.rows = row.rows.wrapping_add(pay[0]);
        for m in 0..usize::from(d.sp.nsum) {
            row.sum[m] = row.sum[m].wrapping_add(pay[1 + m]);
        }
        row.distinct = row.distinct.wrapping_add(pay[dist_pay_last(d)]);
        for m in 0..usize::from(d.sp.nmm) {
            let s = &pay[dist_pay_mm(d, m)..];
            if s[1] != 0 {
                dist_mm_offer(
                    mm.as_mut_ptr().add(3 * m),
                    ((d.sp.mm_max >> m) & 1) != 0,
                    crate::abi::pg_leaves::u64_p::<u8>(s[0]),
                    (s[1] - 1) as u32,
                    ptr::null_mut(),
                );
            }
        }
    }
}
unsafe fn row_emit(
    d: &CSiftParDistinct,
    row: &mut CSiftParDistinctRow,
    mm: &[u64; 3 * SIFT_PAR_DISTINCT_MM_MAX],
    fn_cb: EachRowFn,
    arg: *mut c_void,
) {
    for m in 0..usize::from(d.sp.nmm) {
        if mm[3 * m + 1] != 0 {
            row.mm[m] =
                CSiftStrRef { p: crate::abi::pg_leaves::u64_p::<u8>(mm[3 * m]), len: (mm[3 * m + 1] - 1) as u32 };
        }
    }
    unsafe { fn_cb(arg, row) };
}
pub unsafe extern "C" fn sift_par_distinct_each(
    d_raw: *const sift_abi::handles::SiftParDistinct,
    fn_cb: EachRowFn,
    arg: *mut c_void,
) {
    unsafe {
        let d = &*d_raw.cast::<CSiftParDistinct>();
        let (scans, results) = (d.scans.sealed(), d.results.sealed());
        if !d.grouped {
            let mut row: CSiftParDistinctRow = FromZeros::new_zeroed();
            let mut mm = [0u64; 3 * SIFT_PAR_DISTINCT_MM_MAX];
            for (w, r) in scans.iter().zip(results) {
                row_add(d, &mut row, &mut mm, keytab_pay(&w.keys, keytab_at(&w.keys, 0)));
                row.distinct = row.distinct.wrapping_add(r.cnt);
            }
            row_emit(d, &mut row, &mm, fn_cb, arg);
            return;
        }
        if d.direct {
            for id in 0..d.sp.direct_n {
                let mut row: CSiftParDistinctRow = FromZeros::new_zeroed();
                row.key[0] = (d.sp.direct_lo as u64).wrapping_add(u64::from(id));
                let mut mm = [0u64; 3 * SIFT_PAR_DISTINCT_MM_MAX];
                for w in scans {
                    row_add(d, &mut row, &mut mm, keytab_pay(&w.keys, keytab_at(&w.keys, id)));
                }
                if row.rows > 0 {
                    row_emit(d, &mut row, &mm, fn_cb, arg);
                }
            }
            return;
        }
        for (w, r) in scans.iter().zip(results) {
            {
                let (ew, mut o) = (w.keys.ew as usize, r.out);
                while !o.is_null() {
                    let (on, base) = ((*o).n as usize, (*o).ent.as_ptr());
                    for i in 0..on {
                        let e = base.add(i * ew);
                        let k = keytab_key(e);
                        let mut row: CSiftParDistinctRow = FromZeros::new_zeroed();
                        row.str_p = k.p;
                        row.len = k.len;
                        sift_pg_base::guard::copy_opt(k.w, row.key.as_mut_ptr(), usize::from(d.sp.kw));
                        let mut mm = [0u64; 3 * SIFT_PAR_DISTINCT_MM_MAX];
                        row_add(d, &mut row, &mut mm, e.add(SIFT_KEY_HEAD + usize::from(d.sp.kw)));
                        row_emit(d, &mut row, &mm, fn_cb, arg);
                    }
                    o = (*o).next;
                }
            }
        }
    }
}
fn input_key(d: &CSiftParDistinct, w: &DistScan, id: u32, direct: &mut u64) -> CSiftTabKey {
    if d.direct {
        *direct = (d.sp.direct_lo as u64).wrapping_add(u64::from(id));
        CSiftTabKey { h: 0, w: ptr::from_ref(direct), p: ptr::null(), len: 0 }
    } else {
        unsafe { keytab_key(keytab_at(&w.keys, id)) }
    }
}
unsafe fn input_values(d: &CSiftParDistinct, w: &DistScan, chunk: &[u64], val_cb: EachValueFn, arg: *mut c_void) {
    unsafe {
        for rec in chunk.chunks_exact(rec_bytes(d) / size_of::<u64>()) {
            let pair = CSiftDuPair::from_words([rec[0], rec.get(1).copied().unwrap_or(0)]);
            let mut direct = 0u64;
            let id = if d.grouped { pair.gid1 - 1 } else { 0 };
            let key = input_key(d, w, id, &mut direct);
            let str_val = if d.sp.vstr {
                let vk = keytab_key(keytab_at(&w.vals, pair.val as u32));
                CSiftStrRef { p: vk.p, len: vk.len }
            } else {
                CSiftStrRef { p: ptr::null(), len: 0 }
            };
            val_cb(arg, key.w, CSiftStrRef { p: key.p, len: key.len }, pair.val, str_val);
        }
    }
}
pub unsafe fn sift_par_distinct_each_input(
    d_raw: *const CSiftParDistinct,
    row_cb: EachRowFn,
    val_cb: EachValueFn,
    arg: *mut c_void,
) {
    unsafe {
        let d = &*d_raw;
        for w in d.scans.sealed() {
            for id in 0..w.keys.count {
                let pay = keytab_pay(&w.keys, keytab_at(&w.keys, id));
                if *pay == 0 {
                    continue;
                }
                let mut direct = 0u64;
                let mut mm = [0u64; 3 * SIFT_PAR_DISTINCT_MM_MAX];
                let k = input_key(d, w, id, &mut direct);
                let mut r: CSiftParDistinctRow = FromZeros::new_zeroed();
                r.str_p = k.p;
                r.len = k.len;
                sift_pg_base::guard::copy_opt(k.w, r.key.as_mut_ptr(), usize::from(d.sp.kw));
                row_add(d, &mut r, &mut mm, pay);
                row_emit(d, &mut r, &mm, row_cb, arg);
            }
            for p in 0..SIFT_RADIX_PARTS {
                for chunk in w.raw.chunks(p) {
                    input_values(d, w, chunk, val_cb, arg);
                }
            }
        }
    }
}
pub unsafe extern "C" fn sift_par_distinct_bits_or(
    bits: *const *const u64,
    nbits: c_int,
    nwords: u32,
    t: c_int,
    nthreads: c_int,
    out: *mut u64,
) -> u64 {
    unsafe {
        let lo = (u64::from(nwords) * (t as u64) / (nthreads as u64)) as usize;
        let hi = (u64::from(nwords) * ((t + 1) as u64) / (nthreads as u64)) as usize;
        let mut set = 0u64;
        for i in lo..hi {
            let mut x = 0u64;
            for b in 0..(nbits as usize) {
                x |= *(*bits.add(b)).add(i);
            }
            if !out.is_null() {
                *out.add(i) = x;
            }
            set += u64::from(x.count_ones());
        }
        set
    }
}
