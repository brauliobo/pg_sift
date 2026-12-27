//! Safe Rust execution loops for PG-evaluated expressions, COALESCE fast paths,
//! single-input value caching, and calendar-step run propagation (`src/agg/expr/eval_pg.c`).

use sift_host::SiftError;

pub const VEC_LEN: usize = 2048;
pub const VEC_WORDS: usize = VEC_LEN / 64;

/// Compact snapshot of one `SiftCoalesceArg` needed by the safe Rust loops.
#[derive(Copy, Clone, Debug, Default)]
pub struct CoalArgSpec {
    pub is_const: bool,
    pub const_isnull: bool,
    pub in_idx: usize,
    pub const_val: u64,
}

/// Host abstraction over `SiftAggPgExpr` / `SiftVec` / `SiftValCache` / `SiftVxOut`.
pub trait ExprEvalHost {
    fn check_interrupts(&mut self) -> Result<(), SiftError>;
    fn eval_one_row(&mut self, r: u16, to_cache: bool) -> Result<(u64, bool, usize), SiftError>;
    fn eval_rows_mask(&mut self, mask: &[u64], nw: usize) -> Result<(), SiftError> {
        for (w, &word) in mask.iter().enumerate().take(nw) {
            let mut b = word;
            while b != 0 {
                let bit = b.trailing_zeros() as u16;
                b &= b - 1;
                let r = (w as u16) * 64 + bit;
                let (v, isnull, _) = self.eval_one_row(r, false)?;
                self.set_eval_row(r, v, isnull);
            }
        }
        Ok(())
    }
    fn set_eval_row(&mut self, r: u16, val: u64, isnull: bool);
    fn copy_eval_datum(&mut self, val: u64) -> Result<u64, SiftError>;
    fn vec_valid_at(&self, in_idx: usize, r: u16) -> bool;
    fn vec_nan_at(&self, in_idx: usize, r: u16) -> bool;
    fn vec_valid_word(&self, in_idx: usize, w: usize) -> u64;
    fn coal_eval_vec_row(&mut self, in_idx: usize, r: u16, nan: bool) -> Result<u64, SiftError>;
    fn coal_can_put_vec(&self, in_idx: usize) -> bool;
    fn coal_put_const_batch(&mut self, val: u64, mask: &[u64], nw: usize) -> Result<(), SiftError>;
    fn coal_put_const_row(&mut self, val: u64, r: u16) -> Result<(), SiftError>;
    fn coal_put_vec_word(&mut self, in_idx: usize, take: u64, w: u16) -> Result<(), SiftError>;
    fn derive_put_mask(
        &mut self,
        mask: &[u64],
        nw: usize,
        all_valid: &mut bool,
    ) -> Result<(), SiftError>;
    fn derive_end(&mut self, all_valid: bool) -> Result<(), SiftError>;
    fn reset_result_cx(&mut self) -> Result<(), SiftError>;
    fn reset_econtext(&mut self) -> Result<(), SiftError>;
    fn resolve(&mut self) -> Result<(), SiftError>;
    fn has_val_cache(&self) -> bool;
    fn val_cache_disabled(&self) -> bool;
    fn teardown_val_cache(&mut self) -> Result<(), SiftError>;
    fn val_cache_step_row(&mut self, r: u16) -> Result<(), SiftError>;
    fn val_cache_finish_batch(&mut self) -> Result<(), SiftError>;
    fn has_step(&self) -> bool;
    fn step_runs(
        &mut self,
        heads_mask: &mut [u64; VEC_WORDS],
        head_of: &mut [u16; VEC_LEN],
    ) -> Result<u16, SiftError>;
    fn copy_eval_from_head(&mut self, dst: u16, src: u16);
    fn zero_out_valid(&mut self);
    fn or_out_valid_word(&mut self, w: usize, bits: u64);
    fn eval_row_is_null(&self, r: u16) -> bool;
    fn eval_row_val(&self, r: u16) -> u64;
    fn eval_byval(&self) -> bool;
}

#[inline]
pub(crate) fn mask_nwords(n_raw: u16) -> usize {
    usize::from(n_raw).div_ceil(64).min(VEC_WORDS)
}

#[inline]
pub(crate) fn mask_any(mask: &[u64], nw: usize) -> bool {
    mask[..nw].iter().any(|&w| w != 0)
}

#[inline]
pub(crate) fn mask_count(mask: &[u64], nw: usize) -> u16 {
    mask[..nw].iter().map(|w| w.count_ones() as u16).sum()
}

/// Safe Rust implementation of `sift_agg_coal_eval`.
pub fn run_coal_eval(
    host: &mut impl ExprEvalHost,
    args: &[CoalArgSpec],
    all_simple: bool,
    mask: &[u64],
    n_raw: u16,
) -> Result<(), SiftError> {
    let nw = mask_nwords(n_raw);
    let mut rem = [0u64; VEC_WORDS];
    rem[..nw].copy_from_slice(&mask[..nw]);
    let byval = host.eval_byval();
    for ca in args {
        if !mask_any(&rem, nw) {
            return Ok(());
        }
        if ca.is_const {
            if ca.const_isnull {
                continue;
            }
            for (w, &word) in rem.iter().enumerate().take(nw) {
                let mut b = word;
                while b != 0 {
                    let bit = b.trailing_zeros() as u16;
                    b &= b - 1;
                    let r = (w as u16) * 64 + bit;
                    let v = if !byval {
                        host.copy_eval_datum(ca.const_val)?
                    } else {
                        ca.const_val
                    };
                    host.set_eval_row(r, v, false);
                }
            }
            return Ok(());
        }
        for (w, rem_word) in rem.iter_mut().enumerate().take(nw) {
            let mut b = *rem_word;
            while b != 0 {
                let bit = b.trailing_zeros() as u16;
                b &= b - 1;
                let r = (w as u16) * 64 + bit;
                let nan = host.vec_nan_at(ca.in_idx, r);
                if !nan && !host.vec_valid_at(ca.in_idx, r) {
                    continue;
                }
                *rem_word &= !(1u64 << bit);
                let v = host.coal_eval_vec_row(ca.in_idx, r, nan)?;
                host.set_eval_row(r, v, false);
            }
        }
    }
    if all_simple {
        for (w, &word) in rem.iter().enumerate().take(nw) {
            let mut b = word;
            while b != 0 {
                let bit = b.trailing_zeros() as u16;
                b &= b - 1;
                let r = (w as u16) * 64 + bit;
                host.set_eval_row(r, 0, true);
            }
        }
    } else if mask_any(&rem, nw) {
        host.eval_rows_mask(&rem, nw)?;
    }
    Ok(())
}

/// Safe Rust implementation of `sift_agg_pgexpr_eval_rows`.
pub fn run_eval_rows(
    host: &mut impl ExprEvalHost,
    coal_active: bool,
    coal_all_simple: bool,
    coal_args: &[CoalArgSpec],
    mask: &[u64],
    n_raw: u16,
) -> Result<(), SiftError> {
    if coal_active {
        return run_coal_eval(host, coal_args, coal_all_simple, mask, n_raw);
    }
    let nw = mask_nwords(n_raw);
    host.eval_rows_mask(mask, nw)
}

/// Safe Rust implementation of `sift_agg_pgexpr_eval`.
pub fn run_pgexpr_eval(
    host: &mut impl ExprEvalHost,
    coal_active: bool,
    coal_all_simple: bool,
    coal_args: &[CoalArgSpec],
    mask: &[u64],
    n_raw: u16,
) -> Result<(), SiftError> {
    host.check_interrupts()?;
    host.reset_result_cx()?;
    if host.has_val_cache() && host.val_cache_disabled() {
        host.teardown_val_cache()?;
    }
    if host.has_val_cache() {
        let nw = mask_nwords(n_raw);
        for (w, &word) in mask.iter().enumerate().take(nw) {
            let mut b = word;
            while b != 0 {
                let bit = b.trailing_zeros() as u16;
                b &= b - 1;
                let r = (w as u16) * 64 + bit;
                host.val_cache_step_row(r)?;
            }
        }
        return host.val_cache_finish_batch();
    }
    if !host.has_step() {
        return run_eval_rows(host, coal_active, coal_all_simple, coal_args, mask, n_raw);
    }
    let mut heads_mask = [0u64; VEC_WORDS];
    let mut head_of = [0u16; VEC_LEN];
    let _ = host.step_runs(&mut heads_mask, &mut head_of)?;
    run_eval_rows(
        host,
        coal_active,
        coal_all_simple,
        coal_args,
        &heads_mask,
        n_raw,
    )?;
    let nw = mask_nwords(n_raw);
    for w in 0..nw {
        let mut b = mask[w] & !heads_mask[w];
        while b != 0 {
            let bit = b.trailing_zeros() as u16;
            b &= b - 1;
            let r = (w as u16) * 64 + bit;
            host.copy_eval_from_head(r, head_of[usize::from(r)]);
        }
    }
    Ok(())
}

/// Safe Rust implementation of `sift_agg_coal_derive`.
pub fn run_coal_derive(
    host: &mut impl ExprEvalHost,
    coal_all_simple: bool,
    coal_args: &[CoalArgSpec],
    mask: &[u64],
    n_raw: u16,
    mut all_valid: bool,
) -> Result<(), SiftError> {
    let nw = mask_nwords(n_raw);
    let mut rem = [0u64; VEC_WORDS];
    rem[..nw].copy_from_slice(&mask[..nw]);
    let mut fallback = false;
    host.reset_result_cx()?;
    host.zero_out_valid();
    for ca in coal_args {
        if !mask_any(&rem, nw) {
            break;
        }
        if ca.is_const {
            if ca.const_isnull {
                continue;
            }
            host.coal_put_const_batch(ca.const_val, &rem, nw)?;
            for (w, word) in rem.iter_mut().enumerate().take(nw) {
                host.or_out_valid_word(w, *word);
                *word = 0;
            }
            break;
        }
        if !host.coal_can_put_vec(ca.in_idx) {
            fallback = true;
            break;
        }
        for (w, word) in rem.iter_mut().enumerate().take(nw) {
            let take = *word & host.vec_valid_word(ca.in_idx, w);
            if take == 0 {
                continue;
            }
            host.or_out_valid_word(w, take);
            *word &= !take;
            host.coal_put_vec_word(ca.in_idx, take, w as u16)?;
        }
    }
    if mask_count(&rem, nw) > 0 {
        if coal_all_simple && !fallback {
            all_valid = false;
        } else {
            run_eval_rows(host, true, coal_all_simple, coal_args, &rem, n_raw)?;
            host.derive_put_mask(&rem, nw, &mut all_valid)?;
        }
    }
    host.derive_end(all_valid)
}

/// Safe Rust implementation of `sift_agg_pgexpr_derive_row`.
pub fn run_derive_row(
    host: &mut impl ExprEvalHost,
    coal_active: bool,
    coal_all_simple: bool,
    coal_args: &[CoalArgSpec],
    r: u16,
    all_valid: &mut bool,
) -> Result<(), SiftError> {
    let w = usize::from(r >> 6);
    let bit = 1u64 << (r & 63);
    if coal_active {
        let mut fallback = false;
        for ca in coal_args {
            if ca.is_const {
                if ca.const_isnull {
                    continue;
                }
                host.or_out_valid_word(w, bit);
                host.coal_put_const_row(ca.const_val, r)?;
                return Ok(());
            }
            if !host.coal_can_put_vec(ca.in_idx) {
                fallback = true;
                break;
            }
            if !host.vec_valid_at(ca.in_idx, r) {
                continue;
            }
            host.or_out_valid_word(w, bit);
            host.coal_put_vec_word(ca.in_idx, bit, w as u16)?;
            return Ok(());
        }
        if coal_all_simple && !fallback {
            *all_valid = false;
            return Ok(());
        }
    }
    let (v, isnull, _) = host.eval_one_row(r, false)?;
    host.set_eval_row(r, v, isnull);
    if isnull {
        *all_valid = false;
        return Ok(());
    }
    host.or_out_valid_word(w, bit);
    host.coal_put_const_row(v, r)
}

/// Safe Rust implementation of `sift_agg_pgexpr_derive`.
pub fn run_pgexpr_derive(
    host: &mut impl ExprEvalHost,
    coal_active: bool,
    coal_all_simple: bool,
    coal_args: &[CoalArgSpec],
    mask: &[u64],
    n_raw: u16,
    all_active: bool,
) -> Result<(), SiftError> {
    host.resolve()?;
    if coal_active && !host.has_step() {
        host.check_interrupts()?;
        return run_coal_derive(host, coal_all_simple, coal_args, mask, n_raw, all_active);
    }
    run_pgexpr_eval(host, coal_active, coal_all_simple, coal_args, mask, n_raw)?;
    host.zero_out_valid();
    let mut all_valid = all_active;
    let nw = mask_nwords(n_raw);
    host.derive_put_mask(mask, nw, &mut all_valid)?;
    host.derive_end(all_valid)
}
