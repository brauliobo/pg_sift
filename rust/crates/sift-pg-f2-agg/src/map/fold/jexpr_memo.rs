use crate::consts::{MJ_SRC_ATTR, MJ_SRC_KDIM, MJ_SRC_LDIM};
use crate::leaf::ops::sift_pg_map_eval_jexpr;
use crate::map::abi::CMapPreagg;
use core::ptr;
use sift_abi::agg::{SVEC_BOOL, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_STRVIEW};
use sift_host::SiftError;
use sift_pg_agg_abi::svec_typed::{SvecMut, SvecSlice};
use sift_pg_agg_exec::abi::vec::SVEC_DICT32;
use sift_pg_agg_exec::{CSiftBatchSel, CSiftVec};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_vec::VEC_LEN;

const MAX_MEMO_INS: usize = 8;
const JEXPR_MEMO_EMPTY: u16 = u16::MAX;
const NULL_MIX: u64 = 0x9e37_79b9_7f4a_7c15;

#[derive(Copy, Clone)]
enum MemoValid<'a> {
    All,
    None,
    Bits(&'a [u64]),
}
impl MemoValid<'_> {
    #[inline(always)]
    fn at(self, r: usize) -> bool {
        match self {
            Self::All => true,
            Self::None => false,
            Self::Bits(words) => ((words[r >> 6] >> (r & 63)) & 1) != 0,
        }
    }
}

struct MemoCol<'a> {
    valid: MemoValid<'a>,
    slice: SvecSlice<'a>,
}
impl<'a> MemoCol<'a> {
    const EMPTY: Self = Self { valid: MemoValid::None, slice: SvecSlice::Bool(&[]) };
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
fn hash_inputs(cols: &[MemoCol<'_>], r: usize) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for col in cols {
        let val = if !col.valid.at(r) {
            NULL_MIX
        } else {
            match col.slice {
                SvecSlice::Bool(xs) => u64::from(xs[r]),
                SvecSlice::I32(xs) => u64::from(xs[r] as u32),
                SvecSlice::Dict32(xs) => u64::from(xs[r]),
                SvecSlice::I64(xs) => xs[r] as u64,
                SvecSlice::F64(xs) => xs[r],
                SvecSlice::StrView(xs) => {
                    let sv = &xs[r];
                    let mut sh = u64::from(sv.len);
                    for &b in unsafe { sv.as_bytes() } {
                        sh = (sh ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
                    }
                    sh
                }
                _ => 0,
            }
        };
        h = mix64(h ^ val);
    }
    h
}

#[inline]
fn inputs_equal(cols: &[MemoCol<'_>], a: usize, b: usize) -> bool {
    for col in cols {
        let (va, vb) = (col.valid.at(a), col.valid.at(b));
        if va != vb {
            return false;
        }
        if !va {
            continue;
        }
        let eq = match col.slice {
            SvecSlice::Bool(xs) => xs[a] == xs[b],
            SvecSlice::I32(xs) => xs[a] == xs[b],
            SvecSlice::Dict32(xs) => xs[a] == xs[b],
            SvecSlice::I64(xs) => xs[a] == xs[b],
            SvecSlice::F64(xs) => xs[a] == xs[b],
            SvecSlice::StrView(xs) => {
                let (sa, sb) = (&xs[a], &xs[b]);
                sa.len == sb.len && {
                    let (ba, bb) = unsafe { (sa.as_bytes(), sb.as_bytes()) };
                    ba.as_ptr() == bb.as_ptr() || ba == bb
                }
            }
            _ => false,
        };
        if !eq {
            return false;
        }
    }
    true
}

unsafe fn scatter_out_vec(out: &mut CSiftVec, bs: &CSiftBatchSel, dup_src: &[u16]) -> Result<(), SiftError> {
    let (n, nw) = (usize::from(bs.n_raw), usize::from(bs.n_raw).div_ceil(64));
    let mut data = unsafe { SvecMut::from_raw(out.ty(), out.data_mut_ptr(), n) }?;
    let mask = (!bs.all_active).then_some(&bs.mask[..nw]);
    let valid =
        (!out.all_valid && !out.valid_mut_ptr().is_null()).then(|| unsafe { opt_slice_mut(out.valid_mut_ptr(), nw) });
    let nan_ptr = out.nan_ptr().cast_mut();
    let nan = (!nan_ptr.is_null()).then(|| unsafe { opt_slice_mut(nan_ptr, nw) });
    data.scatter_copies(&dup_src[..n], mask, valid, nan)
}

pub(super) unsafe fn eval_jexpr_memo_rs(
    mr: &mut CMapPreagg<'_>,
    bs: *const CSiftBatchSel,
) -> Result<(), sift_host::SiftError> {
    if bs.is_null() {
        return Ok(());
    }
    unsafe {
        let run = mr.run;
        let dc = &mut mr.dim_ctx;
        let nj = dc.njexpr.max(0) as usize;
        if nj == 0 {
            return Ok(());
        }
        let bsr = &*bs;
        let (n_active, n_raw) = (usize::from(bsr.n_active), usize::from(bsr.n_raw));
        if n_active < 4 {
            crate::map::emit::map_dim_eval_jexpr_rs(mr, bs)?;
            return Ok(());
        }
        for j in 0..nj {
            let mj = &mut dc.jexpr[j];
            let nin = mj.nin.clamp(0, 256) as usize;
            let mut ins: [*const CSiftVec; 256] = [ptr::null(); 256];
            for (c, islot) in ins.iter_mut().enumerate().take(nin) {
                *islot = match mj.src_kind[c] {
                    MJ_SRC_ATTR => run.out().vec(mj.pay[c]),
                    MJ_SRC_LDIM => ptr::addr_of!(dc.lvec[mj.pay[c] as usize]),
                    MJ_SRC_KDIM => ptr::addr_of!(dc.kvec[mj.pay[c] as usize]),
                    _ => ptr::addr_of!(mr.ev[0]),
                };
            }
            let mut cols = [const { MemoCol::EMPTY }; MAX_MEMO_INS];
            let can_memo = nin > 0
                && nin <= MAX_MEMO_INS
                && ins[..nin].iter().enumerate().all(|(c, &vp)| {
                    let Some(v) = vp.as_ref() else { return false };
                    if !v.nan_ptr().is_null()
                        || !matches!(v.ty(), SVEC_BOOL | SVEC_I32 | SVEC_DICT32 | SVEC_I64 | SVEC_F64 | SVEC_STRVIEW)
                    {
                        return false;
                    }
                    if !v.all_valid && v.valid_mut_ptr().is_null() {
                        cols[c] = MemoCol::EMPTY;
                        return true;
                    }
                    let Some(slice) = SvecSlice::from_raw(v.ty(), v.data_mut_ptr(), n_raw) else { return false };
                    let valid = if v.all_valid {
                        MemoValid::All
                    } else {
                        MemoValid::Bits(opt_slice(v.valid_mut_ptr(), n_raw.div_ceil(64)))
                    };
                    cols[c] = MemoCol { valid, slice };
                    true
                });
            if !can_memo {
                sift_pg_map_eval_jexpr(mj.pg, ins.as_ptr(), bs, ptr::addr_of_mut!(mj.out_vec).cast::<u8>())?;
            } else {
                let cap = (n_active * 2).next_power_of_two().clamp(16, 4096);
                let mask = cap - 1;
                let mut tab_raw = [core::mem::MaybeUninit::<u16>::uninit(); 4096];
                let tab_ptr: *mut u16 = tab_raw.as_mut_ptr().cast();
                let tab = opt_slice_mut(tab_ptr, cap);
                let mut dup_src_raw = [core::mem::MaybeUninit::<u16>::uninit(); VEC_LEN];
                let dup_ptr: *mut u16 = dup_src_raw.as_mut_ptr().cast();
                let dup_src = opt_slice_mut(dup_ptr, VEC_LEN);
                let mut uniq_bs: CSiftBatchSel = sift_pg_base::zero::FromZeros::new_zeroed();
                uniq_bs.n_raw = bsr.n_raw;
                let in_cols = &cols[..nin];
                let (mut tab_init, mut uniq_count, mut has_dups) = (false, 0u16, false);
                let (mut prev_r, mut prev_src) = (0usize, JEXPR_MEMO_EMPTY);
                let mut visit = |r: usize| {
                    if prev_src != JEXPR_MEMO_EMPTY && inputs_equal(in_cols, prev_r, r) {
                        (dup_src[r], has_dups) = (prev_src, true);
                        return;
                    }
                    if !tab_init {
                        if prev_src == JEXPR_MEMO_EMPTY {
                            dup_src[r] = r as u16;
                            uniq_bs.mask[r >> 6] |= 1u64 << (r & 63);
                            (uniq_count, prev_r, prev_src) = (1, r, r as u16);
                            return;
                        }
                        tab.fill(JEXPR_MEMO_EMPTY);
                        tab_init = true;
                        tab[(hash_inputs(in_cols, prev_r) as usize) & mask] = prev_src;
                    }
                    let mut pos = (hash_inputs(in_cols, r) as usize) & mask;
                    loop {
                        let cur = tab[pos];
                        if cur == JEXPR_MEMO_EMPTY {
                            (tab[pos], dup_src[r]) = (r as u16, r as u16);
                            uniq_bs.mask[r >> 6] |= 1u64 << (r & 63);
                            uniq_count += 1;
                            (prev_r, prev_src) = (r, r as u16);
                            break;
                        }
                        if inputs_equal(in_cols, usize::from(cur), r) {
                            (dup_src[r], has_dups, prev_r, prev_src) = (cur, true, r, cur);
                            break;
                        }
                        pos = (pos + 1) & mask;
                    }
                };
                if bsr.all_active {
                    (0..n_raw).for_each(visit);
                } else {
                    for (wi, &word) in bsr.mask[..n_raw.div_ceil(64)].iter().enumerate() {
                        let (mut bits, base) = (word, wi << 6);
                        while bits != 0 {
                            visit(base + bits.trailing_zeros() as usize);
                            bits &= bits - 1;
                        }
                    }
                }
                uniq_bs.n_active = uniq_count;
                uniq_bs.all_active = uniq_count == bsr.n_raw;
                sift_pg_map_eval_jexpr(
                    mj.pg,
                    ins.as_ptr(),
                    ptr::addr_of!(uniq_bs),
                    ptr::addr_of_mut!(mj.out_vec).cast::<u8>(),
                )?;
                if has_dups {
                    scatter_out_vec(&mut mj.out_vec, bsr, dup_src)?;
                }
            }
            if !mj.is_jexpr {
                run.out().replace_derived(mj.idx as usize, ptr::addr_of_mut!(mj.out_vec));
            }
        }
        Ok(())
    }
}
