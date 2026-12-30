use crate::common::err_failed;
use crate::consts::{MJ_SRC_ATTR, MJ_SRC_KDIM, MJ_SRC_LDIM};
use crate::leaf::ops::sift_pg_map_eval_jexpr;
use crate::map::abi::CMapPreagg;
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_abi::agg::{SVEC_BOOL, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_STRVIEW};
use sift_pg_agg_exec::abi::vec::SVEC_DICT32;
use sift_pg_agg_exec::gather::sift_gather_width;
use sift_pg_agg_exec::{CSiftBatchSel, CSiftStrView, CSiftVec};
use sift_vec::VEC_LEN;

const MAX_MEMO_INS: usize = 8;
const JEXPR_MEMO_EMPTY: u16 = u16::MAX;

#[inline]
fn type_hashable(t: u32) -> bool {
    matches!(
        t,
        SVEC_BOOL | SVEC_I32 | SVEC_DICT32 | SVEC_I64 | SVEC_F64 | SVEC_STRVIEW
    )
}

#[inline]
unsafe fn vec_valid_at(v: &CSiftVec, r: usize) -> bool {
    if v.all_valid {
        true
    } else if v.valid.is_null() {
        false
    } else {
        ((unsafe { *v.valid.add(r >> 6) } >> (r & 63)) & 1) != 0
    }
}

#[inline]
fn mix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}

#[inline]
unsafe fn hash_inputs(ins: &[*const CSiftVec], r: usize) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &vp in ins {
        let v = unsafe { &*vp };
        if !unsafe { vec_valid_at(v, r) } {
            h = mix64(h ^ 0x9e37_79b9_7f4a_7c15);
            continue;
        }
        let val = match v.r#type {
            SVEC_BOOL => u64::from(unsafe { *v.data.cast::<u8>().add(r) }),
            SVEC_I32 | SVEC_DICT32 => {
                u64::from(unsafe { core::ptr::read_unaligned(v.data.cast::<u32>().add(r)) })
            }
            SVEC_I64 | SVEC_F64 => unsafe {
                core::ptr::read_unaligned(v.data.cast::<u64>().add(r))
            },
            SVEC_STRVIEW => {
                let sv = unsafe { &*v.data.cast::<CSiftStrView>().add(r) };
                let bytes = unsafe { sv.as_bytes() };
                let mut sh = u64::from(sv.len);
                for &b in bytes {
                    sh = (sh ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
                }
                sh
            }
            _ => 0,
        };
        h = mix64(h ^ val);
    }
    h
}

unsafe fn inputs_equal(ins: &[*const CSiftVec], a: usize, b: usize) -> bool {
    for &vp in ins {
        let v = unsafe { &*vp };
        let va = unsafe { vec_valid_at(v, a) };
        let vb = unsafe { vec_valid_at(v, b) };
        if va != vb {
            return false;
        }
        if !va {
            continue;
        }
        let eq = match v.r#type {
            SVEC_BOOL => unsafe { *v.data.cast::<u8>().add(a) == *v.data.cast::<u8>().add(b) },
            SVEC_I32 | SVEC_DICT32 => unsafe {
                core::ptr::read_unaligned(v.data.cast::<u32>().add(a))
                    == core::ptr::read_unaligned(v.data.cast::<u32>().add(b))
            },
            SVEC_I64 | SVEC_F64 => unsafe {
                core::ptr::read_unaligned(v.data.cast::<u64>().add(a))
                    == core::ptr::read_unaligned(v.data.cast::<u64>().add(b))
            },
            SVEC_STRVIEW => unsafe {
                let sa = &*v.data.cast::<CSiftStrView>().add(a);
                let sb = &*v.data.cast::<CSiftStrView>().add(b);
                if sa.len != sb.len {
                    false
                } else {
                    let ba = sa.as_bytes();
                    let bb = sb.as_bytes();
                    ba.as_ptr() == bb.as_ptr() || ba == bb
                }
            },
            _ => false,
        };
        if !eq {
            return false;
        }
    }
    true
}

#[inline]
unsafe fn copy_elem(data: *mut u8, src: usize, r: usize, w: usize) {
    unsafe {
        match w {
            8 => {
                let p = data.cast::<u64>();
                *p.add(r) = *p.add(src);
            }
            16 => {
                let p = data.cast::<[u64; 2]>();
                *p.add(r) = *p.add(src);
            }
            4 => {
                let p = data.cast::<u32>();
                *p.add(r) = *p.add(src);
            }
            _ => sift_pg_base::guard::copy_opt(data.add(src * w), data.add(r * w), w),
        }
    }
}

unsafe fn scatter_out_vec(out: &mut CSiftVec, bs: &CSiftBatchSel, dup_src: &[u16]) {
    if out.data.is_null() {
        return;
    }
    let w = sift_gather_width(out.r#type);
    let data = out.data.cast::<u8>();
    let fast_valid = (out.all_valid || out.valid.is_null()) && out.nan.is_null();
    if bs.all_active && fast_valid {
        let n = usize::from(bs.n_raw);
        for (r, &ds) in dup_src[..n].iter().enumerate() {
            let src = usize::from(ds);
            if src != r {
                unsafe { copy_elem(data, src, r, w) };
            }
        }
        return;
    }
    let nw = usize::from(bs.n_raw).div_ceil(64);
    for wi in 0..nw {
        let mut bits = bs.mask[wi];
        let base = wi << 6;
        while bits != 0 {
            let tz = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let r = base + tz;
            let src = usize::from(dup_src[r]);
            if src == r {
                continue;
            }
            unsafe {
                if !out.all_valid && !out.valid.is_null() {
                    let sv = ((*out.valid.add(src >> 6) >> (src & 63)) & 1) != 0;
                    if sv {
                        *out.valid.add(r >> 6) |= 1u64 << (r & 63);
                        copy_elem(data, src, r, w);
                    }
                } else {
                    copy_elem(data, src, r, w);
                }
                if !out.nan.is_null() {
                    let sn = ((*out.nan.add(src >> 6) >> (src & 63)) & 1) != 0;
                    if sn {
                        *out.nan.cast_mut().add(r >> 6) |= 1u64 << (r & 63);
                    }
                }
            }
        }
    }
}

pub(super) unsafe fn eval_jexpr_memo_rs(
    m: *mut CMapPreagg,
    bs: *const CSiftBatchSel,
    err: *mut SiftErrBuf,
) {
    if m.is_null() || bs.is_null() {
        return;
    }
    unsafe {
        let mr = &mut *m;
        let em = &(*mr.u).em;
        let dc = &mut mr.dim_ctx;
        let nj = dc.njexpr.max(0) as usize;
        if nj == 0 {
            return;
        }
        let bsr = &*bs;
        let n_active = usize::from(bsr.n_active);
        if n_active < 4 {
            let _ = crate::map::emit::map_dim_eval_jexpr_rs(m, bs, err);
            return;
        }
        let nw = usize::from(bsr.n_raw).div_ceil(64);
        for j in 0..nj {
            let mj = &mut dc.jexpr[j];
            let nin = mj.nin.clamp(0, 256) as usize;
            let mut ins: [*const CSiftVec; 256] = [ptr::null(); 256];
            for (c, islot) in ins.iter_mut().enumerate().take(nin) {
                *islot = match mj.src_kind[c] {
                    MJ_SRC_ATTR => *em.out.add(mj.pay[c] as usize),
                    MJ_SRC_LDIM => ptr::addr_of!(dc.lvec[mj.pay[c] as usize]),
                    MJ_SRC_KDIM => ptr::addr_of!(dc.kvec[mj.pay[c] as usize]),
                    _ => ptr::addr_of!(mr.ev[0]),
                };
            }
            let can_memo = n_active >= 4
                && nin > 0
                && nin <= MAX_MEMO_INS
                && ins[..nin]
                    .iter()
                    .all(|&vp| !vp.is_null() && (*vp).nan.is_null() && type_hashable((*vp).r#type));
            if !can_memo {
                crate::common::or_err(
                    err,
                    sift_pg_map_eval_jexpr(
                        mj.pg,
                        ins.as_ptr(),
                        bs,
                        ptr::addr_of_mut!(mj.out_vec).cast::<u8>(),
                    ),
                    (),
                );
            } else {
                let cap = (n_active * 2).next_power_of_two().clamp(16, 4096);
                let mask = cap - 1;
                let mut tab_raw = [core::mem::MaybeUninit::<u16>::uninit(); 4096];
                let tab = {
                    let ptr: *mut u16 = tab_raw.as_mut_ptr().cast();
                    sift_pg_base::guard::opt_slice_mut(ptr, cap)
                };
                let mut tab_init = false;
                let mut dup_src_raw = [core::mem::MaybeUninit::<u16>::uninit(); VEC_LEN];
                let dup_src = {
                    let ptr: *mut u16 = dup_src_raw.as_mut_ptr().cast();
                    sift_pg_base::guard::opt_slice_mut(ptr, VEC_LEN)
                };
                let mut uniq_bs: CSiftBatchSel = sift_pg_base::zero::FromZeros::new_zeroed();
                uniq_bs.n_raw = bsr.n_raw;
                let mut uniq_count = 0u16;
                let mut has_dups = false;
                let in_slice = &ins[..nin];
                let mut prev_r = 0usize;
                let mut prev_src = JEXPR_MEMO_EMPTY;
                let mut visit = |r: usize| {
                    if prev_src != JEXPR_MEMO_EMPTY && inputs_equal(in_slice, prev_r, r) {
                        dup_src[r] = prev_src;
                        has_dups = true;
                        return;
                    }
                    if !tab_init {
                        if prev_src == JEXPR_MEMO_EMPTY {
                            dup_src[r] = r as u16;
                            uniq_bs.mask[r >> 6] |= 1u64 << (r & 63);
                            uniq_count = 1;
                            prev_r = r;
                            prev_src = r as u16;
                            return;
                        }
                        tab.fill(JEXPR_MEMO_EMPTY);
                        tab_init = true;
                        let first_pos = (hash_inputs(in_slice, prev_r) as usize) & mask;
                        tab[first_pos] = prev_src;
                    }
                    let mut pos = (hash_inputs(in_slice, r) as usize) & mask;
                    loop {
                        let cur = tab[pos];
                        if cur == JEXPR_MEMO_EMPTY {
                            tab[pos] = r as u16;
                            dup_src[r] = r as u16;
                            uniq_bs.mask[r >> 6] |= 1u64 << (r & 63);
                            uniq_count += 1;
                            prev_r = r;
                            prev_src = r as u16;
                            break;
                        }
                        if inputs_equal(in_slice, usize::from(cur), r) {
                            dup_src[r] = cur;
                            has_dups = true;
                            prev_r = r;
                            prev_src = cur;
                            break;
                        }
                        pos = (pos + 1) & mask;
                    }
                };
                if bsr.all_active {
                    for r in 0..usize::from(bsr.n_raw) {
                        visit(r);
                    }
                } else {
                    for wi in 0..nw {
                        let mut bits = bsr.mask[wi];
                        let base = wi << 6;
                        while bits != 0 {
                            let tz = bits.trailing_zeros() as usize;
                            bits &= bits - 1;
                            visit(base + tz);
                        }
                    }
                }
                uniq_bs.n_active = uniq_count;
                uniq_bs.all_active = uniq_count == bsr.n_raw;
                crate::common::or_err(
                    err,
                    sift_pg_map_eval_jexpr(
                        mj.pg,
                        ins.as_ptr(),
                        ptr::addr_of!(uniq_bs),
                        ptr::addr_of_mut!(mj.out_vec).cast::<u8>(),
                    ),
                    (),
                );
                if !err_failed(err) && has_dups {
                    scatter_out_vec(&mut mj.out_vec, bsr, dup_src);
                }
            }
            if err_failed(err) {
                return;
            }
            if !mj.is_jexpr {
                let dst_idx = (em.ncols + em.nel + mj.idx) as usize;
                *em.out.add(dst_idx) = ptr::addr_of_mut!(mj.out_vec);
            }
        }
    }
}
