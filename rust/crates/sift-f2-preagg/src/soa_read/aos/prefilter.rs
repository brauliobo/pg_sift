//! Predicate-first dimension filtering for PAG2 v8/v9 SoA micro-blocks.
//!
//! Evaluates `PreaggReadSpec::dim_bound` on constrained dimension columns before
//! decoding remaining dimensions, `rows`, measures, bins, per-fact payloads,
//! sketches, or distinct sets. Surviving cell indices are collected in
//! `scratch.sel` so sparse micro-blocks materialize only matching AoS cells.

use sift_host::SiftError;

use crate::soa::codec::{SIFT_SOA_CODEC_OMIT, decode_u64, decode_u64_sparse};
use crate::soa::pack::str_dim;
use crate::soa::prune::{PreaggReadSpec, SoaDecodeStats};
use crate::soa::span_match::{SpanMatcher, ord_key, point_hash_contains};
use crate::soa_read::aos::{DecodeScratch, ensure_len};
use crate::soa_read::{DecodedStreamEntry, resolve_stream_fast};
use crate::wire::{DimKind, PreaggCubeDesc, SIFT_PREAGG_MAX_DIMS, corrupt};

/// Result of predicate-first dim filtering over one micro-block.
pub(crate) struct PrefilterOutcome {
    /// Number of surviving cells (`0..=n`). When `nsel == n`, all cells match
    /// and the caller uses the dense path (`sel = None`). When `0 < nsel < n`,
    /// surviving indices are in `scratch.sel[..nsel]`.
    pub nsel: usize,
    /// Bit `d` set if dim `d` was decoded densely into `scratch.bound_dims[d][..n]`.
    pub decoded_dim_mask: u16,
    /// Bit `d` set if dim `d` was decoded sparsely into `scratch.bound_dims[d][..nsel]`,
    /// aligned 1-to-1 with `scratch.sel[..nsel]`.
    pub sparse_dim_mask: u16,
    /// Bit `d` set if dim `d` is known to be all-zero (OMIT or absent stream).
    pub zero_dim_mask: u16,
}

#[inline(always)]
fn compact_sparse_dims(
    bound_dims: &mut [Vec<u64>; SIFT_PREAGG_MAX_DIMS],
    mut mask: u16,
    w: usize,
    r: usize,
) {
    while mask != 0 {
        let pd = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        bound_dims[pd][w] = bound_dims[pd][r];
    }
}

#[inline(always)]
fn filter_indices(
    n: usize,
    sel_active: &mut bool,
    sel: &mut Vec<u32>,
    mut keep: impl FnMut(usize) -> bool,
) -> usize {
    if !*sel_active {
        sel.clear();
        for i in 0..n {
            if keep(i) {
                sel.push(i as u32);
            }
        }
        if sel.len() < n {
            *sel_active = true;
        }
        sel.len()
    } else {
        let mut w = 0usize;
        for r in 0..sel.len() {
            let idx = sel[r];
            if keep(idx as usize) {
                sel[w] = idx;
                w += 1;
            }
        }
        sel.truncate(w);
        w
    }
}

/// Compiles/reuses per-dimension [`SpanMatcher`]s once per granule and orders
/// constrained dimensions from most selective / cheapest to broadest.
pub(crate) fn prepare_prefilter(
    cd: &PreaggCubeDesc,
    spec: &PreaggReadSpec,
    scratch: &mut DecodeScratch,
) {
    let ndims = usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS);
    let dim_limit_mask = if ndims >= 16 {
        u16::MAX
    } else {
        (1u16 << ndims) - 1
    };
    let eff_bound_mask = spec.bound_mask & dim_limit_mask;
    if eff_bound_mask == 0 {
        scratch.bound_order_len = 0;
        return;
    }

    let mut ranked = [(0u8, (0u8, 0u64)); SIFT_PREAGG_MAX_DIMS];
    let mut count = 0usize;
    for d in 0..ndims {
        if (eff_bound_mask & (1u16 << d)) == 0 {
            continue;
        }
        let b = &spec.dim_bound[d];
        let rank = if b.require_null {
            (0u8, 0u64)
        } else if !b.has_lo && !b.has_hi && b.spans.is_empty() {
            if !b.require_nonnull {
                continue;
            }
            (0u8, 1u64)
        } else {
            let uns = cd.dim_kind_at(d).is_some_and(DimKind::is_unsigned);
            let m = scratch.dim_matchers[d].get_or_build(b, uns);
            if matches!(m, SpanMatcher::Empty) {
                (0u8, 2u64)
            } else {
                let (cat, sub) = m.selectivity_rank();
                (cat.saturating_add(1), sub)
            }
        };
        ranked[count] = (d as u8, rank);
        count += 1;
    }

    for i in 1..count {
        let cur = ranked[i];
        let mut j = i;
        while j > 0 && ranked[j - 1].1 > cur.1 {
            ranked[j] = ranked[j - 1];
            j -= 1;
        }
        ranked[j] = cur;
    }
    for (i, &(d, _)) in ranked[..count].iter().enumerate() {
        scratch.bound_order[i] = d;
    }
    scratch.bound_order_len = count;
}

#[inline(always)]
fn filter_sparse_indices(
    sel: &mut Vec<u32>,
    save_d: Option<usize>,
    vals: &[u64],
    bound_dims: &mut [Vec<u64>; SIFT_PREAGG_MAX_DIMS],
    sparse_dim_mask: u16,
    mut keep: impl FnMut(usize, usize) -> bool,
) -> usize {
    let mut w = 0usize;
    for r in 0..sel.len() {
        let idx = sel[r];
        if keep(r, idx as usize) {
            sel[w] = idx;
            if let Some(sd) = save_d {
                bound_dims[sd][w] = vals[r];
            }
            if sparse_dim_mask != 0 {
                compact_sparse_dims(bound_dims, sparse_dim_mask, w, r);
            }
            w += 1;
        }
    }
    sel.truncate(w);
    w
}

macro_rules! dispatch_span_matcher {
    ($matcher:expr, $on_all:expr, $on_empty:expr, |$pred:ident| $run:expr) => {
        match $matcher {
            SpanMatcher::All => $on_all,
            SpanMatcher::Empty => $on_empty,
            SpanMatcher::Range { lo_u, span, .. } => {
                let (lo_u, span) = (*lo_u, *span);
                let $pred = |v: u64| v.wrapping_sub(lo_u) <= span;
                $run
            }
            SpanMatcher::TwoSpans { lo0, w0, lo1, w1, .. } => {
                let (lo0, w0, lo1, w1) = (*lo0, *w0, *lo1, *w1);
                let $pred = |v: u64| v.wrapping_sub(lo0) <= w0 || v.wrapping_sub(lo1) <= w1;
                $run
            }
            SpanMatcher::PointHash {
                slots,
                shift,
                mask,
                sentinel,
                ..
            } => {
                let (shift, mask, sentinel) = (*shift, *mask, *sentinel);
                let $pred = |v: u64| point_hash_contains(slots, shift, mask, sentinel, v);
                $run
            }
            SpanMatcher::SortedSpans {
                spans_ord,
                spans_uw,
                uns,
            } => {
                if spans_uw.len() <= 4 {
                    let $pred = |v: u64| {
                        for &(lo_u, w) in spans_uw {
                            if v.wrapping_sub(lo_u) <= w {
                                return true;
                            }
                        }
                        false
                    };
                    $run
                } else {
                    let uns = *uns;
                    let $pred = |v: u64| {
                        let k_ord = ord_key(v as i64, uns);
                        let idx = spans_ord.partition_point(|&(_, hi)| hi < k_ord);
                        idx < spans_ord.len() && spans_ord[idx].0 <= k_ord
                    };
                    $run
                }
            }
        }
    };
}

#[allow(clippy::too_many_arguments)]
fn filter_vals<const HAS_NULLS: bool>(
    n: usize,
    vals: &[u64],
    flags: &[u64],
    null_bit: u64,
    keep_null: bool,
    matcher: &SpanMatcher,
    sel_active: &mut bool,
    sel: &mut Vec<u32>,
) -> usize {
    dispatch_span_matcher!(
        matcher,
        if HAS_NULLS && !keep_null {
            filter_indices(n, sel_active, sel, |i| (flags[i] & null_bit) == 0)
        } else if *sel_active {
            sel.len()
        } else {
            n
        },
        if HAS_NULLS && keep_null {
            filter_indices(n, sel_active, sel, |i| (flags[i] & null_bit) != 0)
        } else {
            0
        },
        |pred| if HAS_NULLS {
            filter_indices(n, sel_active, sel, |i| {
                if (flags[i] & null_bit) != 0 {
                    keep_null
                } else {
                    pred(vals[i])
                }
            })
        } else {
            filter_indices(n, sel_active, sel, |i| pred(vals[i]))
        }
    )
}

#[allow(clippy::too_many_arguments)]
fn filter_vals_sparse<const HAS_NULLS: bool>(
    vals: &[u64],
    flags: &[u64],
    null_bit: u64,
    keep_null: bool,
    matcher: &SpanMatcher,
    sel: &mut Vec<u32>,
    save_d: Option<usize>,
    bound_dims: &mut [Vec<u64>; SIFT_PREAGG_MAX_DIMS],
    sparse_dim_mask: u16,
) -> usize {
    dispatch_span_matcher!(
        matcher,
        if HAS_NULLS && !keep_null {
            filter_sparse_indices(sel, save_d, vals, bound_dims, sparse_dim_mask, |_, i| {
                (flags[i] & null_bit) == 0
            })
        } else {
            if let Some(sd) = save_d {
                bound_dims[sd][..sel.len()].copy_from_slice(vals);
            }
            sel.len()
        },
        if HAS_NULLS && keep_null {
            filter_sparse_indices(sel, save_d, vals, bound_dims, sparse_dim_mask, |_, i| {
                (flags[i] & null_bit) != 0
            })
        } else {
            0
        },
        |pred| if HAS_NULLS {
            filter_sparse_indices(sel, save_d, vals, bound_dims, sparse_dim_mask, |r, i| {
                if (flags[i] & null_bit) != 0 {
                    keep_null
                } else {
                    pred(vals[r])
                }
            })
        } else {
            filter_sparse_indices(sel, save_d, vals, bound_dims, sparse_dim_mask, |r, _| {
                pred(vals[r])
            })
        }
    )
}

#[allow(clippy::too_many_arguments)]
fn filter_null_bit(
    n: usize,
    flags: &[u64],
    null_bit: u64,
    want_null: bool,
    sel_active: &mut bool,
    sel: &mut Vec<u32>,
    bound_dims: &mut [Vec<u64>; SIFT_PREAGG_MAX_DIMS],
    sparse_dim_mask: u16,
) -> usize {
    if !*sel_active {
        filter_indices(n, sel_active, sel, |i| {
            ((flags[i] & null_bit) != 0) == want_null
        })
    } else if sparse_dim_mask == 0 {
        filter_indices(n, sel_active, sel, |i| {
            ((flags[i] & null_bit) != 0) == want_null
        })
    } else {
        let mut w = 0usize;
        for r in 0..sel.len() {
            let idx = sel[r];
            if ((flags[idx as usize] & null_bit) != 0) == want_null {
                sel[w] = idx;
                compact_sparse_dims(bound_dims, sparse_dim_mask, w, r);
                w += 1;
            }
        }
        sel.truncate(w);
        w
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn prefilter_block_dims(
    cd: &PreaggCubeDesc,
    spec: &PreaggReadSpec,
    entries: &[DecodedStreamEntry],
    id_to_idx: &[u8; 256],
    payload: &[u8],
    verified: &mut [bool],
    stats: &mut SoaDecodeStats,
    n: usize,
    flags_or: u64,
    scratch: &mut DecodeScratch,
) -> Result<PrefilterOutcome, SiftError> {
    let order_len = scratch.bound_order_len;
    if order_len == 0 {
        return Ok(PrefilterOutcome {
            nsel: n,
            decoded_dim_mask: 0,
            sparse_dim_mask: 0,
            zero_dim_mask: 0,
        });
    }
    let order = scratch.bound_order;

    let mut sel_active = false;
    let mut nsel = n;
    let mut decoded_dim_mask = 0u16;
    let mut sparse_dim_mask = 0u16;
    let mut zero_dim_mask = 0u16;
    let mut sel = core::mem::take(&mut scratch.sel);
    if sel.capacity() < n {
        sel.reserve(n - sel.capacity());
    }

    let res = (|| -> Result<PrefilterOutcome, SiftError> {
        for &d_u8 in &order[..order_len] {
            let d = usize::from(d_u8);
            let b = &spec.dim_bound[d];
            let null_bit = 1u64 << d;
            let has_nulls = (flags_or & null_bit) != 0;

            if b.require_null {
                nsel = if has_nulls {
                    filter_null_bit(
                        n,
                        &scratch.flags[..n],
                        null_bit,
                        true,
                        &mut sel_active,
                        &mut sel,
                        &mut scratch.bound_dims,
                        sparse_dim_mask,
                    )
                } else {
                    0
                };
            } else if !b.has_lo && !b.has_hi && b.spans.is_empty() {
                if b.require_nonnull && has_nulls {
                    nsel = filter_null_bit(
                        n,
                        &scratch.flags[..n],
                        null_bit,
                        false,
                        &mut sel_active,
                        &mut sel,
                        &mut scratch.bound_dims,
                        sparse_dim_mask,
                    );
                }
            } else if matches!(scratch.dim_matchers[d].matcher(), SpanMatcher::Empty) {
                nsel = if has_nulls && !b.require_nonnull {
                    filter_null_bit(
                        n,
                        &scratch.flags[..n],
                        null_bit,
                        true,
                        &mut sel_active,
                        &mut sel,
                        &mut scratch.bound_dims,
                        sparse_dim_mask,
                    )
                } else {
                    0
                };
            } else {
                let uns = cd.dim_kind_at(d).is_some_and(DimKind::is_unsigned);
                let se =
                    resolve_stream_fast(entries, id_to_idx, payload, str_dim(d), verified, stats)?;
                let is_omit = match se {
                    None => true,
                    Some(e) if e.codec == SIFT_SOA_CODEC_OMIT => {
                        if e.len != 0 {
                            return Err(corrupt("invalid soa dim stream"));
                        }
                        true
                    }
                    Some(_) => false,
                };

                if is_omit {
                    zero_dim_mask |= 1u16 << d;
                    let zero_ok = scratch.dim_matchers[d].matcher().matches_key(0);
                    let keep_null = !b.require_nonnull;
                    if !has_nulls {
                        if !zero_ok {
                            nsel = 0;
                        }
                    } else if keep_null != zero_ok {
                        nsel = filter_null_bit(
                            n,
                            &scratch.flags[..n],
                            null_bit,
                            keep_null,
                            &mut sel_active,
                            &mut sel,
                            &mut scratch.bound_dims,
                            sparse_dim_mask,
                        );
                    } else if !zero_ok {
                        nsel = 0;
                    }
                } else if sel_active && nsel * 2 < n {
                    let se = se.unwrap();
                    ensure_len(&mut scratch.tmp, nsel);
                    if !decode_u64_sparse(
                        se.codec,
                        &payload[se.off..se.off + se.len],
                        n,
                        !uns,
                        &sel[..nsel],
                        &mut scratch.tmp[..nsel],
                    ) {
                        return Err(corrupt("invalid soa dim stream"));
                    }
                    let save_d = ((spec.dim_mask & (1u16 << d)) != 0).then_some(d);
                    if let Some(sd) = save_d {
                        ensure_len(&mut scratch.bound_dims[sd], nsel);
                    }
                    let vals = &scratch.tmp[..nsel];
                    let flags = &scratch.flags[..n];
                    let matcher = scratch.dim_matchers[d].matcher();
                    nsel = if has_nulls {
                        filter_vals_sparse::<true>(
                            vals,
                            flags,
                            null_bit,
                            !b.require_nonnull,
                            matcher,
                            &mut sel,
                            save_d,
                            &mut scratch.bound_dims,
                            sparse_dim_mask,
                        )
                    } else {
                        filter_vals_sparse::<false>(
                            vals,
                            flags,
                            null_bit,
                            true,
                            matcher,
                            &mut sel,
                            save_d,
                            &mut scratch.bound_dims,
                            sparse_dim_mask,
                        )
                    };
                    if save_d.is_some() {
                        sparse_dim_mask |= 1u16 << d;
                    }
                } else {
                    let se = se.unwrap();
                    ensure_len(&mut scratch.bound_dims[d], n);
                    if !decode_u64(
                        se.codec,
                        &payload[se.off..se.off + se.len],
                        n,
                        !uns,
                        &mut scratch.bound_dims[d][..n],
                    ) {
                        return Err(corrupt("invalid soa dim stream"));
                    }
                    decoded_dim_mask |= 1u16 << d;
                    let vals = &scratch.bound_dims[d][..n];
                    let flags = &scratch.flags[..n];
                    let matcher = scratch.dim_matchers[d].matcher();
                    nsel = if has_nulls {
                        filter_vals::<true>(
                            n,
                            vals,
                            flags,
                            null_bit,
                            !b.require_nonnull,
                            matcher,
                            &mut sel_active,
                            &mut sel,
                        )
                    } else {
                        filter_vals::<false>(
                            n,
                            vals,
                            flags,
                            null_bit,
                            true,
                            matcher,
                            &mut sel_active,
                            &mut sel,
                        )
                    };
                }
            }

            if nsel == 0 {
                return Ok(PrefilterOutcome {
                    nsel: 0,
                    decoded_dim_mask,
                    sparse_dim_mask,
                    zero_dim_mask,
                });
            }
        }

        Ok(PrefilterOutcome {
            nsel,
            decoded_dim_mask,
            sparse_dim_mask,
            zero_dim_mask,
        })
    })();

    scratch.sel = sel;
    res
}
