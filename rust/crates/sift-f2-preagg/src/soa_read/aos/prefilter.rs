//! Predicate-first dimension filtering for PAG2 v8/v9 SoA micro-blocks.
//!
//! Evaluates `PreaggReadSpec::dim_bound` on constrained dimension columns before
//! decoding remaining dimensions, `rows`, measures, bins, per-fact payloads,
//! sketches, or distinct sets. Surviving cell indices are collected in
//! `scratch.sel` so sparse micro-blocks materialize only matching AoS cells.

use sift_host::SiftError;

use crate::soa::codec::{SIFT_SOA_CODEC_OMIT, decode_u64};
use crate::soa::pack::str_dim;
use crate::soa::prune::{DimBound, PreaggReadSpec, SoaDecodeStats, key_matches_bound};
use crate::soa_read::aos::{DecodeScratch, ensure_len};
use crate::soa_read::{DecodedStreamEntry, resolve_stream_fast};
use crate::wire::{DimKind, PreaggCubeDesc, SIFT_PREAGG_MAX_DIMS, corrupt};

/// Result of predicate-first dim filtering over one micro-block.
pub(crate) struct PrefilterOutcome {
    /// Number of surviving cells (`0..=n`). When `nsel == n`, all cells match
    /// and the caller uses the dense path (`sel = None`). When `0 < nsel < n`,
    /// surviving indices are in `scratch.sel[..nsel]`.
    pub nsel: usize,
    /// Bit `d` set if dim `d` was decoded into `scratch.bound_dims[d][..n]`.
    pub decoded_dim_mask: u16,
    /// Bit `d` set if dim `d` is known to be all-zero (OMIT or absent stream).
    pub zero_dim_mask: u16,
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

enum RangeFast {
    Empty,
    Span(u64, u64),
    General,
}

#[inline(always)]
fn range_fast(uns: bool, b: &DimBound) -> RangeFast {
    if !b.spans.is_empty() || !b.has_lo || !b.has_hi {
        return RangeFast::General;
    }
    let empty = if uns {
        (b.lo as u64) > (b.hi as u64)
    } else {
        b.lo > b.hi
    };
    if empty {
        return RangeFast::Empty;
    }
    let lo_u = b.lo as u64;
    RangeFast::Span(lo_u, (b.hi as u64).wrapping_sub(lo_u))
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
    let ndims = usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS);
    let dim_limit_mask = if ndims >= 16 {
        u16::MAX
    } else {
        (1u16 << ndims) - 1
    };
    let eff_bound_mask = spec.bound_mask & dim_limit_mask;
    if eff_bound_mask == 0 {
        return Ok(PrefilterOutcome {
            nsel: n,
            decoded_dim_mask: 0,
            zero_dim_mask: 0,
        });
    }

    let mut sel_active = false;
    let mut nsel = n;
    let mut decoded_dim_mask = 0u16;
    let mut zero_dim_mask = 0u16;
    let mut sel = core::mem::take(&mut scratch.sel);
    if sel.capacity() < n {
        sel.reserve(n - sel.capacity());
    }

    let res = (|| -> Result<PrefilterOutcome, SiftError> {
        for d in 0..ndims {
            if (eff_bound_mask & (1u16 << d)) == 0 {
                continue;
            }
            let b = &spec.dim_bound[d];
            let null_bit = 1u64 << d;
            let has_nulls = (flags_or & null_bit) != 0;

            if b.require_null {
                if !has_nulls {
                    return Ok(PrefilterOutcome {
                        nsel: 0,
                        decoded_dim_mask,
                        zero_dim_mask,
                    });
                }
                let flags = &scratch.flags[..n];
                nsel = filter_indices(n, &mut sel_active, &mut sel, |i| {
                    (flags[i] & null_bit) != 0
                });
                if nsel == 0 {
                    return Ok(PrefilterOutcome {
                        nsel: 0,
                        decoded_dim_mask,
                        zero_dim_mask,
                    });
                }
                continue;
            }

            if !b.has_lo && !b.has_hi && b.spans.is_empty() {
                if b.require_nonnull && has_nulls {
                    let flags = &scratch.flags[..n];
                    nsel = filter_indices(n, &mut sel_active, &mut sel, |i| {
                        (flags[i] & null_bit) == 0
                    });
                    if nsel == 0 {
                        return Ok(PrefilterOutcome {
                            nsel: 0,
                            decoded_dim_mask,
                            zero_dim_mask,
                        });
                    }
                }
                continue;
            }

            let uns = cd.dim_kind_at(d).is_some_and(DimKind::is_unsigned);
            let se = resolve_stream_fast(entries, id_to_idx, payload, str_dim(d), verified, stats)?;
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
                let zero_ok = key_matches_bound(0, uns, b);
                if !has_nulls {
                    if !zero_ok {
                        return Ok(PrefilterOutcome {
                            nsel: 0,
                            decoded_dim_mask,
                            zero_dim_mask,
                        });
                    }
                } else {
                    let flags = &scratch.flags[..n];
                    let keep_null = !b.require_nonnull;
                    nsel = filter_indices(n, &mut sel_active, &mut sel, |i| {
                        if (flags[i] & null_bit) != 0 {
                            keep_null
                        } else {
                            zero_ok
                        }
                    });
                    if nsel == 0 {
                        return Ok(PrefilterOutcome {
                            nsel: 0,
                            decoded_dim_mask,
                            zero_dim_mask,
                        });
                    }
                }
                continue;
            }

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

            if !has_nulls {
                match range_fast(uns, b) {
                    RangeFast::Empty => {
                        return Ok(PrefilterOutcome {
                            nsel: 0,
                            decoded_dim_mask,
                            zero_dim_mask,
                        });
                    }
                    RangeFast::Span(lo_u, span) => {
                        nsel = filter_indices(n, &mut sel_active, &mut sel, |i| {
                            vals[i].wrapping_sub(lo_u) <= span
                        });
                    }
                    RangeFast::General => {
                        nsel = filter_indices(n, &mut sel_active, &mut sel, |i| {
                            key_matches_bound(vals[i] as i64, uns, b)
                        });
                    }
                }
            } else {
                let keep_null = !b.require_nonnull;
                match range_fast(uns, b) {
                    RangeFast::Empty => {
                        nsel = filter_indices(n, &mut sel_active, &mut sel, |i| {
                            (flags[i] & null_bit) != 0 && keep_null
                        });
                    }
                    RangeFast::Span(lo_u, span) => {
                        nsel = filter_indices(n, &mut sel_active, &mut sel, |i| {
                            if (flags[i] & null_bit) != 0 {
                                keep_null
                            } else {
                                vals[i].wrapping_sub(lo_u) <= span
                            }
                        });
                    }
                    RangeFast::General => {
                        nsel = filter_indices(n, &mut sel_active, &mut sel, |i| {
                            if (flags[i] & null_bit) != 0 {
                                keep_null
                            } else {
                                key_matches_bound(vals[i] as i64, uns, b)
                            }
                        });
                    }
                }
            }

            if nsel == 0 {
                return Ok(PrefilterOutcome {
                    nsel: 0,
                    decoded_dim_mask,
                    zero_dim_mask,
                });
            }
        }

        Ok(PrefilterOutcome {
            nsel,
            decoded_dim_mask,
            zero_dim_mask,
        })
    })();

    scratch.sel = sel;
    res
}
