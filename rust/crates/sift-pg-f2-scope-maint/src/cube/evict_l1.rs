use crate::f2::consts::SIFT_SCOPE_L1_MIN;
use crate::f2::cube::abi::{
    KeyAccC, SIFT_MEAS_ASIDE, SIFT_SCOPE_DSETS_CAP, SiftScopeRowsC, SiftScopeShapeC, sift_f2a_sbld_evict_l1_info,
    sift_f2a_sbld_l1_materialize,
};
use crate::f2::cube::cube::scope_month_of;
use crate::f2::cube::dirty::{mm_set, mm_test, mm_zero};
use crate::f2::cube::palloc;
use crate::f2::cube::topk::sift_rs_f2a_mmap_add;
use crate::f2::cube::wire::wire_zig;
use core::ffi::c_char;
use sift_pg_base::pg::PgBytes;
const SIFT_L1_ROWBUF_FOLD: usize = 256 * 1024;
const L1_PUSH_STACK_BYTES: usize = 2048;
/// The open rows one key may hold packed: they take several times their size when they become tables.
const fn rowbuf_share(budget: usize) -> usize {
    budget / 64
}
use crate::f2::cube::common::SIFT_L1_ROWBUF_FOLD_SMALL;
struct StackRowBuf<'a> {
    dst: &'a mut PgBytes<'a>,
    buf: [u8; L1_PUSH_STACK_BYTES],
    len: usize,
}
impl<'a> StackRowBuf<'a> {
    #[inline]
    fn new(dst: &'a mut PgBytes<'a>) -> Self {
        Self { dst, buf: [0u8; L1_PUSH_STACK_BYTES], len: 0 }
    }
    #[inline]
    fn flush(&mut self) -> Result<(), sift_host::SiftError> {
        if self.len > 0 {
            let n = self.len;
            self.len = 0;
            self.dst.append(&self.buf[..n])?;
        }
        Ok(())
    }
    #[inline]
    fn push_bytes(&mut self, src: &[u8]) -> Result<(), sift_host::SiftError> {
        if self.len + src.len() > self.buf.len() {
            self.flush()?;
        }
        if src.len() > self.buf.len() {
            return self.dst.append(src);
        }
        self.buf[self.len..self.len + src.len()].copy_from_slice(src);
        self.len += src.len();
        Ok(())
    }
    #[inline]
    fn push_mask(&mut self, v: crate::f2::cube::abi::SiftMeasMaskC) -> Result<(), sift_host::SiftError> {
        for word in v.w {
            self.push_bytes(&word.to_ne_bytes())?;
        }
        Ok(())
    }
    #[inline]
    fn push_u32(&mut self, v: u32) -> Result<(), sift_host::SiftError> {
        self.push_bytes(&v.to_ne_bytes())
    }
    #[inline]
    fn push_i64(&mut self, v: i64) -> Result<(), sift_host::SiftError> {
        self.push_bytes(&v.to_ne_bytes())
    }
    #[inline]
    fn push_var(&mut self, mut v: u64) -> Result<(), sift_host::SiftError> {
        let mut tmp = [0u8; 10];
        let mut n = 0usize;
        while v >= 0x80 {
            tmp[n] = ((v as u8) & 0x7F) | 0x80;
            n += 1;
            v >>= 7;
        }
        tmp[n] = v as u8;
        n += 1;
        self.push_bytes(&tmp[..n])
    }
}
pub(in crate::cube) fn sift_rs_f2a_sbld_l1_push_rows(
    b: &mut crate::cube::abi::RustScopeBuild,
    k: &mut KeyAccC,
    rows: &SiftScopeRowsC,
    selected: core::ops::Range<u32>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut sh, mut time_leaf) = (SiftScopeShapeC::default(), -1i16);
        sift_f2a_sbld_evict_l1_info(&*b, &mut sh, &mut time_leaf);
        let ht = time_leaf >= 0;
        let rr = &*rows;
        if k.l1_rows.data.is_null() {
            k.l1_rows.data = palloc(1024, false).cast::<c_char>();
            k.l1_rows.len = 0;
            k.l1_rows.maxlen = 1024;
            k.l1_rows.cursor = 0;
            if !k.l1_rows.data.is_null() {
                *k.l1_rows.data = 0;
            }
        }
        let mut skip_mask = mm_zero();
        for m in 0..u32::from(sh.nmeas) {
            let mi = m as usize;
            if rr.meas[mi].is_null() {
                mm_set(&mut skip_mask, m);
            } else if !rr.meas_null[mi].is_null() {
                let mn = rr.meas_null[mi];
                for ri in selected.clone() {
                    if sift_pg_base::guard::opt_slice(mn, rr.n as usize)[ri as usize] == SIFT_MEAS_ASIDE {
                        mm_set(&mut skip_mask, m);
                        break;
                    }
                }
            }
        }
        let mut dim_mask = 0u16;
        for d in 0..u32::from(sh.ndims) {
            if !rr.dim[d as usize].is_null() {
                dim_mask |= 1u16 << d;
            }
        }
        let mut sbuf = StackRowBuf::new(PgBytes::from_mut((&raw mut k.l1_rows).cast()));
        for r in selected {
            let ri = r as usize;
            let has_t = !rr.time.is_null()
                && (rr.time_null.is_null() || { sift_pg_base::guard::opt_slice(rr.time_null, rr.n as usize)[ri] == 0 });
            let mut valid_mask = mm_zero();
            for m in 0..u32::from(sh.nmeas) {
                let mi = m as usize;
                if !mm_test(skip_mask, m)
                    && !rr.meas[mi].is_null()
                    && (rr.meas_null[mi].is_null() || {
                        sift_pg_base::guard::opt_slice(rr.meas_null[mi], rr.n as usize)[ri] == 0
                    })
                {
                    mm_set(&mut valid_mask, m);
                }
            }
            let mut dset_flags = 0u16;
            let mut dset_val = [0i64; SIFT_SCOPE_DSETS_CAP];
            let mem_valid = !rr.member.is_null()
                && (rr.member_null.is_null() || {
                    sift_pg_base::guard::opt_slice(rr.member_null, rr.n as usize)[ri] == 0
                });
            for d in 0..u32::from(sh.ndsets) {
                let di = d as usize;
                let ds_valid = !rr.dset[di].is_null()
                    && (rr.dset_null[di].is_null() || {
                        sift_pg_base::guard::opt_slice(rr.dset_null[di], rr.n as usize)[ri] == 0
                    });
                if ds_valid {
                    dset_flags |= 1u16 << (1 + d);
                    dset_val[di] = sift_pg_base::guard::opt_slice(rr.dset[di], rr.n as usize)[ri];
                } else if d == 0 && rr.dset[0].is_null() && mem_valid {
                    dset_flags |= 1u16 << 1;
                    dset_val[0] = sift_pg_base::guard::opt_slice(rr.member, rr.n as usize)[ri];
                } else if d == 1 && rr.dset[1].is_null() && rr.dset_filter_meas_p1 > 0 && mem_valid {
                    let fm = u32::from(rr.dset_filter_meas_p1 - 1);
                    if fm < u32::from(sh.nmeas) && !mm_test(skip_mask, fm) && mm_test(valid_mask, fm) {
                        dset_flags |= 1u16 << 2;
                        dset_val[1] = sift_pg_base::guard::opt_slice(rr.member, rr.n as usize)[ri];
                    }
                }
            }
            let hdr_flags: u32 =
                u32::from(dim_mask) | (u32::from((if has_t { 1u16 } else { 0u16 }) | dset_flags) << 16);
            sbuf.push_mask(valid_mask)?;
            sbuf.push_mask(skip_mask)?;
            sbuf.push_u32(hdr_flags)?;
            if has_t {
                let t = sift_pg_base::guard::opt_slice(rr.time, rr.n as usize)[ri];
                sbuf.push_i64(t)?;
                if ht {
                    sift_rs_f2a_mmap_add(&mut k.mmap, scope_month_of(t), k.narrivals)?;
                }
            }
            for d in 0..u32::from(sh.ndims) {
                if (dim_mask & (1u16 << d)) != 0 {
                    let di = d as usize;
                    let v = sift_pg_base::guard::opt_slice(rr.dim[di], rr.n as usize)[ri];
                    sbuf.push_var(wire_zig(v))?;
                }
            }
            for m in 0..u32::from(sh.nmeas) {
                if mm_test(valid_mask, m) {
                    let val = sift_pg_base::guard::opt_slice(rr.meas[m as usize], rr.n as usize)[ri];
                    sbuf.push_i64(val)?;
                }
            }
            for d in 0..u32::from(sh.ndsets) {
                if (dset_flags & (1u16 << (1 + d))) != 0 {
                    sbuf.push_var(wire_zig(dset_val[d as usize]))?;
                }
            }
        }
        sbuf.flush()?;
        let fold_at = if k.nrefs + 1 < SIFT_SCOPE_L1_MIN { SIFT_L1_ROWBUF_FOLD_SMALL } else { SIFT_L1_ROWBUF_FOLD };
        if (k.l1_rows.len as usize) >= fold_at.min(rowbuf_share(b.budget)) {
            return sift_f2a_sbld_l1_materialize(b, k);
        }
        Ok(())
    }
}
