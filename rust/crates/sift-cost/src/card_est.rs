//! Four-step zero-I/O cardinality estimator (`card_estimate`,
//! `src/agg/cost/card_est.c`).

use crate::card_stats::{
    CARD_MAX_PREDS, CARD_MCV_MAX, CSTAT_HAS_HIST, CSTAT_HAS_KEY_PRESENT, CSTAT_HAS_MCV,
    CSTAT_HAS_MSTATS, CSTAT_HAS_NDV, CSTAT_HAS_RANGE, CSTAT_HAS_SKIP, CSTAT_HIST_REST,
    CSTAT_KEY_LEAF, CSTAT_SAMPLED, CZONE_KEY_ALL, CZONE_KEY_NONE, CardEst, CardEstBuf,
    CardPartition, CardPredKind, CardPredRef, CardQuerySource, CardStatsSource, CardZone,
    ColCardStatsSource, MCV_IS_HASH, card_scope_rows, clamp01, frac_of, hist_range, mcv_sum,
    null_frac,
};

const DEFAULT_EQ_SEL: f64 = 0.005;
const DEFAULT_KEY_SEL: f64 = 0.01;
const DEFAULT_RANGE_SEL: f64 = 0.3333;
const DEFAULT_PREFIX_SEL: f64 = 0.05;
const PARAM_IN_FRACTION: f64 = 0.05;
const PARAM_IN_MAX: f64 = 32.0;
const MIN_SELECTIVITY: f64 = 1e-9;
const CONF_DEFAULT: f64 = 0.3;
const CONF_LINEAR: f64 = 0.7;
const CONF_NO_SAMPLE: f64 = 0.8;
const SKIP_USEFUL: f64 = 0.85;
const PRED_VALS_SCRATCH: usize = 256;

#[derive(Copy, Clone, Default, Debug)]
struct Single {
    sel: f64,
    conf: f64,
    exact_zero: bool,
}

enum PredVals<'a> {
    Borrowed(&'a [u64]),
    Scratch { off: usize, len: usize },
    Owned(Vec<u64>),
}

impl<'a> PredVals<'a> {
    #[inline]
    fn as_slice<'b>(&'b self, scratch: &'b [u64]) -> &'b [u64]
    where
        'a: 'b,
    {
        match *self {
            Self::Borrowed(s) => s,
            Self::Scratch { off, len } => &scratch[off..off + len],
            Self::Owned(ref v) => v,
        }
    }
}

fn mcv_find<C: ColCardStatsSource>(cs: &C, v: u64, is_hash: bool) -> Option<f64> {
    if (cs.flags() & CSTAT_HAS_MCV) == 0 {
        return None;
    }
    let n = cs.n_mcv().min(CARD_MCV_MAX);
    for i in 0..n {
        let m = cs.mcv(i);
        if m.val_or_hash == v && ((m.flags & MCV_IS_HASH) != 0) == is_hash {
            return Some(f64::from(m.freq));
        }
    }
    None
}

fn eq_rest<C: ColCardStatsSource>(cs: &C) -> (f64, f64) {
    let flags = cs.flags();
    if (flags & CSTAT_HAS_NDV) != 0 {
        let n_mcv = cs.n_mcv().min(CARD_MCV_MAX);
        let rest = (1.0 - mcv_sum(cs) - null_frac(cs)).max(0.0);
        let mut sel = rest / (cs.ndv_est() - (n_mcv as f64)).max(1.0);
        if n_mcv == CARD_MCV_MAX {
            sel = sel.min(f64::from(cs.mcv(n_mcv - 1).freq));
        }
        let conf = if (flags & CSTAT_HAS_MSTATS) != 0 {
            1.0
        } else {
            0.8
        };
        return (sel, conf);
    }
    (DEFAULT_EQ_SEL, CONF_DEFAULT)
}

fn out_of_range<C: ColCardStatsSource>(cs: &C, v: u64, is_hash: bool) -> bool {
    !is_hash
        && (cs.flags() & (CSTAT_HAS_RANGE | CSTAT_SAMPLED)) == CSTAT_HAS_RANGE
        && ((v as i64) < cs.min_i64() || (v as i64) > cs.max_i64())
}

fn prepare_pred_vals<'a>(
    p: &CardPredRef<'a>,
    scratch: &mut [u64],
    scratch_used: &mut usize,
) -> PredVals<'a> {
    if !matches!(p.kind, CardPredKind::Eq | CardPredKind::In) || p.unknown_len || p.vals.len() <= 1
    {
        return PredVals::Borrowed(p.vals);
    }
    let sorted_unique = if p.is_hash {
        p.vals.windows(2).all(|w| w[0] < w[1])
    } else {
        p.vals.windows(2).all(|w| (w[0] as i64) < (w[1] as i64))
    };
    if sorted_unique {
        return PredVals::Borrowed(p.vals);
    }
    let n = p.vals.len();
    if n <= scratch.len().saturating_sub(*scratch_used) {
        let off = *scratch_used;
        let dst = &mut scratch[off..off + n];
        dst.copy_from_slice(p.vals);
        if p.is_hash {
            dst.sort_unstable();
        } else {
            dst.sort_unstable_by_key(|&x| x as i64);
        }
        let mut w = 1usize;
        for r in 1..n {
            if dst[r] != dst[w - 1] {
                dst[w] = dst[r];
                w += 1;
            }
        }
        *scratch_used += w;
        return PredVals::Scratch { off, len: w };
    }
    let mut v = p.vals.to_vec();
    if p.is_hash {
        v.sort_unstable();
    } else {
        v.sort_unstable_by_key(|&x| x as i64);
    }
    v.dedup();
    PredVals::Owned(v)
}

fn vals_lower_bound_i64(vals: &[u64], x: i64) -> usize {
    vals.partition_point(|&v| (v as i64) < x)
}

fn vals_has(vals: &[u64], v: u64, is_hash: bool) -> bool {
    if is_hash {
        vals.binary_search(&v).is_ok()
    } else {
        vals.binary_search_by_key(&(v as i64), |&x| x as i64)
            .is_ok()
    }
}

fn single_eq<C: ColCardStatsSource>(p: &CardPredRef<'_>, cs: &C) -> Single {
    if p.dict_absent {
        return Single {
            sel: 0.0,
            conf: 1.0,
            exact_zero: true,
        };
    }
    let flags = cs.flags();
    let v = p.vals.first().copied().unwrap_or(0);
    if p.is_hash && (flags & CSTAT_HAS_MSTATS) == 0 {
        return Single {
            sel: DEFAULT_EQ_SEL,
            conf: CONF_DEFAULT,
            exact_zero: false,
        };
    }
    let (sel, conf) = if out_of_range(cs, v, p.is_hash) {
        (0.0, 1.0)
    } else if let Some(freq) = mcv_find(cs, v, p.is_hash) {
        (freq, 1.0)
    } else {
        eq_rest(cs)
    };
    Single {
        sel,
        conf,
        exact_zero: sel == 0.0 && conf == 1.0 && (flags & CSTAT_SAMPLED) == 0,
    }
}

fn single_in<C: ColCardStatsSource>(p: &CardPredRef<'_>, cs: &C, pv: &[u64]) -> Single {
    let flags = cs.flags();
    if p.unknown_len {
        let ndv = if (flags & CSTAT_HAS_NDV) != 0 {
            cs.ndv_est().max(1.0)
        } else {
            0.0
        };
        return if ndv > 0.0 {
            Single {
                sel: PARAM_IN_MAX.min(ndv * PARAM_IN_FRACTION) / ndv,
                conf: 0.7,
                exact_zero: false,
            }
        } else {
            Single {
                sel: DEFAULT_KEY_SEL,
                conf: CONF_DEFAULT,
                exact_zero: false,
            }
        };
    }
    let (first, end) =
        if !p.is_hash && (flags & (CSTAT_HAS_RANGE | CSTAT_SAMPLED)) == CSTAT_HAS_RANGE {
            let f = vals_lower_bound_i64(pv, cs.min_i64());
            let max_v = cs.max_i64();
            let e = if max_v == i64::MAX {
                pv.len()
            } else {
                vals_lower_bound_i64(pv, max_v + 1)
            };
            (f, e)
        } else {
            (0, pv.len())
        };
    let slice = &pv[first..end];
    let mut sel = 0.0;
    let mut conf: f64 = 1.0;
    let mut hits = 0usize;
    if (flags & CSTAT_HAS_MCV) != 0 {
        let n_mcv = cs.n_mcv().min(CARD_MCV_MAX);
        for i in 0..n_mcv {
            let m = cs.mcv(i);
            if ((m.flags & MCV_IS_HASH) != 0) == p.is_hash
                && vals_has(slice, m.val_or_hash, p.is_hash)
            {
                sel += f64::from(m.freq);
                hits += 1;
            }
        }
    }
    if slice.len() > hits {
        let (rest_sel, rest_conf) = eq_rest(cs);
        sel += ((slice.len() - hits) as f64) * rest_sel;
        conf = conf.min(rest_conf);
    }
    sel = sel.min(1.0 - null_frac(cs));
    Single {
        sel,
        conf,
        exact_zero: sel == 0.0 && conf == 1.0 && (flags & CSTAT_SAMPLED) == 0,
    }
}

fn mcv_range<C: ColCardStatsSource>(cs: &C, lo: i64, hi: i64) -> f64 {
    if (cs.flags() & CSTAT_HAS_MCV) == 0 {
        return 0.0;
    }
    let n_mcv = cs.n_mcv().min(CARD_MCV_MAX);
    let mut sum = 0.0;
    for i in 0..n_mcv {
        let m = cs.mcv(i);
        if (m.flags & MCV_IS_HASH) == 0
            && (m.val_or_hash as i64) >= lo
            && (m.val_or_hash as i64) <= hi
        {
            sum += f64::from(m.freq);
        }
    }
    sum
}

fn single_range<C: ColCardStatsSource>(p: &CardPredRef<'_>, cs: &C) -> Single {
    let flags = cs.flags();
    let mut lo = if p.has_lo { p.lo } else { i64::MIN };
    let mut hi = if p.has_hi { p.hi } else { i64::MAX };
    if (flags & CSTAT_HAS_RANGE) == 0 {
        return Single {
            sel: DEFAULT_RANGE_SEL,
            conf: CONF_DEFAULT,
            exact_zero: false,
        };
    }
    if lo > hi {
        return Single {
            sel: 0.0,
            conf: 1.0,
            exact_zero: true,
        };
    }
    let sampled = (flags & CSTAT_SAMPLED) != 0;
    let min_v = cs.min_i64();
    let max_v = cs.max_i64();
    if hi < min_v || lo > max_v {
        return if sampled {
            Single {
                sel: DEFAULT_RANGE_SEL,
                conf: CONF_DEFAULT,
                exact_zero: false,
            }
        } else {
            Single {
                sel: 0.0,
                conf: 1.0,
                exact_zero: true,
            }
        };
    }
    let nonnull = 1.0 - null_frac(cs);
    let mut conf = if sampled { CONF_LINEAR } else { 1.0 };
    lo = lo.max(min_v);
    hi = hi.min(max_v);
    let n_mcv = cs.n_mcv().min(CARD_MCV_MAX);
    let mcv_complete = (flags & CSTAT_HAS_MCV) != 0
        && (flags & CSTAT_HAS_NDV) != 0
        && (n_mcv as f64) >= cs.ndv_est()
        && n_mcv > 0;
    let fences = cs.hist_fences();
    let sel = if mcv_complete {
        mcv_range(cs, lo, hi)
    } else if (flags & CSTAT_HAS_HIST) != 0 && fences.len() > 1 {
        let h = hist_range(fences, lo, hi);
        if (flags & CSTAT_HIST_REST) == 0 {
            nonnull * h
        } else {
            mcv_range(cs, lo, hi) + (nonnull - mcv_sum(cs)).max(0.0) * h
        }
    } else {
        conf = CONF_LINEAR;
        let span = if max_v > min_v {
            ((hi as f64) - (lo as f64) + 1.0) / ((max_v as f64) - (min_v as f64) + 1.0)
        } else {
            1.0
        };
        nonnull * span
    };
    Single {
        sel: clamp01(sel),
        conf,
        exact_zero: false,
    }
}

fn single_of<S: CardStatsSource>(s: &S, p: &CardPredRef<'_>, pv: &[u64]) -> Single {
    if p.kind == CardPredKind::ScopeIn {
        let (rows, exact) = card_scope_rows(s, p.vals);
        return Single {
            sel: frac_of(rows as u64, s.total_live_rows()),
            conf: if exact { 1.0 } else { 0.7 },
            exact_zero: exact && rows == 0.0,
        };
    }
    let Some(cs) = s.col(p.col as usize) else {
        return Single {
            sel: DEFAULT_EQ_SEL,
            conf: CONF_DEFAULT,
            exact_zero: false,
        };
    };
    let flags = cs.flags();
    match p.kind {
        CardPredKind::IsNull => Single {
            sel: null_frac(cs),
            conf: 1.0,
            exact_zero: cs.null_rows() == 0 && (flags & CSTAT_SAMPLED) == 0,
        },
        CardPredKind::IsNotNull => Single {
            sel: 1.0 - null_frac(cs),
            conf: 1.0,
            exact_zero: cs.null_rows() == cs.total_rows() && (flags & CSTAT_SAMPLED) == 0,
        },
        CardPredKind::KeyExists | CardPredKind::KeyAbsent => {
            if (flags & CSTAT_HAS_KEY_PRESENT) == 0 {
                let counted =
                    (flags & (CSTAT_HAS_NDV | CSTAT_HAS_RANGE)) != 0 && cs.total_rows() > 0;
                let held = if counted {
                    clamp01(1.0 - null_frac(cs) + frac_of(cs.unheld_rows(), cs.total_rows()))
                } else {
                    DEFAULT_KEY_SEL
                };
                return Single {
                    sel: if p.kind == CardPredKind::KeyExists {
                        held
                    } else {
                        1.0 - held
                    },
                    conf: if counted { CONF_LINEAR } else { CONF_DEFAULT },
                    exact_zero: false,
                };
            }
            let docs = if (flags & CSTAT_KEY_LEAF) != 0 {
                cs.total_rows()
            } else {
                cs.total_rows().saturating_sub(cs.null_rows())
            };
            let part = if p.kind == CardPredKind::KeyExists {
                cs.key_present_rows()
            } else {
                docs.saturating_sub(cs.key_present_rows().min(docs))
            };
            let sel = frac_of(part, cs.total_rows());
            Single {
                sel,
                conf: 1.0,
                exact_zero: sel == 0.0 && (flags & CSTAT_SAMPLED) == 0,
            }
        }
        CardPredKind::Eq => single_eq(p, cs),
        CardPredKind::In => single_in(p, cs, pv),
        CardPredKind::Range => single_range(p, cs),
        CardPredKind::LikePrefix => {
            if p.dict_n == 0 {
                Single {
                    sel: DEFAULT_PREFIX_SEL,
                    conf: CONF_DEFAULT,
                    exact_zero: false,
                }
            } else if p.dict_hi < p.dict_lo {
                Single {
                    sel: 0.0,
                    conf: 1.0,
                    exact_zero: true,
                }
            } else {
                let frac = clamp01(((p.dict_hi - p.dict_lo + 1) as f64) / (p.dict_n as f64));
                Single {
                    sel: frac * (1.0 - null_frac(cs)),
                    conf: 1.0,
                    exact_zero: false,
                }
            }
        }
        CardPredKind::ScopeIn => unreachable!(),
    }
}

fn range_ndv<C: ColCardStatsSource>(cs: &C, z: CardZone) -> f64 {
    let flags = cs.flags();
    let width = (z.max as f64) - (z.min as f64) + 1.0;
    let mut d = width;
    let mut cap = width;
    if (flags & (CSTAT_HAS_NDV | CSTAT_HAS_RANGE)) == (CSTAT_HAS_NDV | CSTAT_HAS_RANGE) {
        let fences = cs.hist_fences();
        if (flags & CSTAT_HAS_HIST) != 0 && fences.len() > 1 {
            let h = hist_range(fences, z.min, z.max);
            if (flags & CSTAT_HIST_REST) == 0 {
                d = h * cs.ndv_est().max(1.0);
            } else {
                let n_mcv = cs.n_mcv().min(CARD_MCV_MAX);
                let mut mcv_hits = 0usize;
                for i in 0..n_mcv {
                    let m = cs.mcv(i);
                    if (m.flags & MCV_IS_HASH) == 0
                        && (m.val_or_hash as i64) >= z.min
                        && (m.val_or_hash as i64) <= z.max
                    {
                        mcv_hits += 1;
                    }
                }
                d = (mcv_hits as f64) + h * (cs.ndv_est() - (n_mcv as f64)).max(0.0);
            }
        } else {
            let full = ((cs.max_i64() as f64) - (cs.min_i64() as f64) + 1.0).max(1.0);
            d = width * cs.ndv_est().max(1.0) / full;
        }
    }
    if (flags & CSTAT_HAS_NDV) != 0 {
        cap = cap.min(cs.ndv_est().max(1.0));
    }
    d.max(1.0).min(cap)
}

fn zone_decides(p: &CardPredRef<'_>, z: CardZone, nrows: u32) -> bool {
    match p.kind {
        CardPredKind::Eq | CardPredKind::In | CardPredKind::Range => z.nnull == 0 && z.min == z.max,
        CardPredKind::IsNull | CardPredKind::IsNotNull => z.nnull == 0 || z.nnull == nrows,
        CardPredKind::KeyExists | CardPredKind::KeyAbsent => {
            (z.flags & (CZONE_KEY_ALL | CZONE_KEY_NONE)) != 0
        }
        CardPredKind::LikePrefix | CardPredKind::ScopeIn => false,
    }
}

fn zone_sel<C: ColCardStatsSource>(
    p: &CardPredRef<'_>,
    cs: &C,
    pv: &[u64],
    z: CardZone,
    nrows: u32,
    single: f64,
) -> f64 {
    let nonnull = nrows.saturating_sub(z.nnull);
    let nn_frac = frac_of(u64::from(nonnull), u64::from(nrows));
    match p.kind {
        CardPredKind::IsNull => 1.0 - nn_frac,
        CardPredKind::IsNotNull => nn_frac,
        CardPredKind::KeyExists => {
            if (z.flags & CZONE_KEY_NONE) != 0 {
                0.0
            } else if (z.flags & CZONE_KEY_ALL) != 0 {
                1.0
            } else {
                single
            }
        }
        CardPredKind::KeyAbsent => {
            if (z.flags & CZONE_KEY_ALL) != 0 {
                0.0
            } else if (z.flags & CZONE_KEY_NONE) != 0 {
                if (cs.flags() & CSTAT_KEY_LEAF) != 0 {
                    1.0
                } else {
                    nn_frac
                }
            } else {
                single
            }
        }
        CardPredKind::Eq | CardPredKind::In => {
            if nonnull == 0 {
                return 0.0;
            }
            if !p.is_hash && !p.unknown_len {
                let at = vals_lower_bound_i64(pv, z.min);
                if at == pv.len() || (pv[at] as i64) > z.max {
                    return 0.0;
                }
                let end = if z.max == i64::MAX {
                    pv.len()
                } else {
                    vals_lower_bound_i64(pv, z.max + 1)
                };
                let count = (end - at) as f64;
                return single.max(nn_frac * (count / range_ndv(cs, z)).min(1.0));
            }
            single
        }
        CardPredKind::Range => {
            let lo = if p.has_lo { p.lo } else { i64::MIN };
            let hi = if p.has_hi { p.hi } else { i64::MAX };
            if nonnull == 0 || hi < z.min || lo > z.max {
                return 0.0;
            }
            if lo <= z.min && hi >= z.max {
                return nn_frac;
            }
            let overlap = ((hi.min(z.max) as f64) - (lo.max(z.min) as f64) + 1.0)
                / ((z.max as f64) - (z.min as f64) + 1.0);
            nn_frac * overlap.max(1.0 / (nrows.max(1) as f64))
        }
        CardPredKind::LikePrefix | CardPredKind::ScopeIn => single,
    }
}

fn joint_ndv_find<S: CardStatsSource>(s: &S, ca: u16, cb: u16) -> f64 {
    if ca == cb {
        return 0.0;
    }
    let (lo, hi) = if ca < cb { (ca, cb) } else { (cb, ca) };
    let n = s.n_joints();
    for i in 0..n {
        let j = s.joint_at(i);
        if j.col_a == lo && j.col_b == hi {
            return j.ndv_est;
        }
    }
    0.0
}

fn joint_backoff<S: CardStatsSource>(s: &S, preds: &[CardPredRef<'_>], p_in: &[f64]) -> f64 {
    let n = p_in.len().min(CARD_MAX_PREDS);
    let mut ord = [(0usize, 0.0f64); CARD_MAX_PREDS];
    for (i, &p) in p_in.iter().take(n).enumerate() {
        ord[i] = (i, p);
    }
    for i in 1..n {
        let key = ord[i];
        let mut j = i;
        while j > 0 && key.1.total_cmp(&ord[j - 1].1).is_lt() {
            ord[j] = ord[j - 1];
            j -= 1;
        }
        ord[j] = key;
    }
    let has_joints = s.n_joints() > 0;
    let total_rows = (s.total_live_rows() as f64).max(1.0);
    let mut r = 1.0;
    let mut e = 1.0;
    for i in 0..n {
        let mut exp_i = e;
        if i > 0 && has_joints {
            let ci = preds[ord[i].0].col;
            if let Some(csi) = s.col(ci as usize)
                && (csi.flags() & CSTAT_HAS_NDV) != 0
            {
                let mut best_exp: Option<f64> = None;
                for prev in &ord[..i] {
                    let cp = preds[prev.0].col;
                    let Some(csp) = s.col(cp as usize) else {
                        continue;
                    };
                    if (csp.flags() & CSTAT_HAS_NDV) == 0 {
                        continue;
                    }
                    let d_ab = joint_ndv_find(s, cp, ci);
                    if d_ab > 0.0 {
                        let d_a = csp.ndv_est().max(1.0);
                        let d_b = csi.ndv_est().max(1.0);
                        let d_max = d_a.max(d_b);
                        let indep = (d_a * d_b).min(total_rows);
                        let dep = if indep > d_max * 1.05 {
                            clamp01((indep / d_ab.max(d_max)).ln() / (indep / d_max).ln())
                        } else {
                            0.0
                        };
                        let cand = e * (1.0 - dep);
                        best_exp = Some(best_exp.map_or(cand, |b| b.min(cand)));
                    }
                }
                if let Some(b) = best_exp {
                    exp_i = b;
                }
            }
        }
        let pi = ord[i].1;
        r *= if exp_i == 1.0 {
            pi
        } else if exp_i == 0.0 {
            1.0
        } else {
            pi.powf(exp_i)
        };
        e /= 2.0;
    }
    r
}

fn part_fraction<Q: CardQuerySource>(q: &Q, pe: CardPartition) -> f64 {
    if !q.has_window() {
        return 1.0;
    }
    let wlo = q.win_lo();
    let whi = q.win_hi();
    if whi < pe.lo || wlo > pe.hi {
        return 0.0;
    }
    let lo = wlo.max(pe.lo);
    let hi = whi.min(pe.hi);
    if pe.hi > pe.lo {
        clamp01(((hi as f64) - (lo as f64) + 1.0) / ((pe.hi as f64) - (pe.lo as f64) + 1.0))
    } else {
        1.0
    }
}

fn param_list_hit<C: ColCardStatsSource>(cs: &C, z: CardZone, nrows: u32) -> f64 {
    if z.nnull >= nrows {
        return 0.0;
    }
    let flags = cs.flags();
    if (flags & CSTAT_HAS_NDV) == 0 || (flags & CSTAT_HAS_RANGE) == 0 {
        return 1.0;
    }
    let ndv = cs.ndv_est().max(1.0);
    let d = range_ndv(cs, z).min(((nrows - z.nnull) as f64).max(1.0));
    if d >= ndv {
        1.0
    } else {
        let k = PARAM_IN_MAX.min(ndv * PARAM_IN_FRACTION);
        1.0 - (1.0 - d / ndv).max(0.0).powf(k)
    }
}

fn skip_factor<S: CardStatsSource>(s: &S, preds: &[CardPredRef<'_>], sg: &[Single]) -> f64 {
    let mut f = 1.0;
    for (p, single) in preds.iter().zip(sg.iter()) {
        if matches!(p.kind, CardPredKind::Eq | CardPredKind::In)
            && let Some(c) = s.col(p.col as usize)
            && (c.flags() & CSTAT_HAS_SKIP) != 0
        {
            let held = 1.0 - (-single.sel * c.skip_keys()).exp();
            if held < SKIP_USEFUL {
                f *= 1.0 - c.skip_cover() + c.skip_cover() * held;
            }
        }
    }
    f
}

/// Evaluates one predicate `pr` against sampled granule `g`, returning its
/// conditional selectivity in `g` and the granule's zone (when applicable).
fn eval_sample_pred<S: CardStatsSource>(
    s: &S,
    pr: &CardPredRef<'_>,
    pv: &[u64],
    single_sel: f64,
    g: usize,
    nrows: u16,
) -> (f64, bool, CardZone) {
    if pr.kind == CardPredKind::ScopeIn {
        return (single_sel, false, CardZone::default());
    }
    let Some(cs) = s.col(pr.col as usize) else {
        return (single_sel, false, CardZone::default());
    };
    let z = s.zone(pr.col as usize, g);
    let p_i = zone_sel(pr, cs, pv, z, u32::from(nrows), single_sel);
    (p_i, true, z)
}

/// Zero-allocation four-step cardinality estimator over borrowed sources (`sift_card_estimate`).
pub fn card_estimate_from<S: CardStatsSource, Q: CardQuerySource>(s: &S, q: &Q) -> CardEstBuf {
    let total_live_rows = s.total_live_rows();
    let total_granules = s.total_granules();
    let n_rows = (total_live_rows as f64).max(1.0);
    let raw_npreds = q.npreds();
    let np = raw_npreds.min(CARD_MAX_PREDS);
    let n_sample = s.n_sample();
    let nparts = s.nparts();
    let sample_full = !s.has_l0() && n_sample > 0 && (n_sample as u64) >= total_granules;

    let mut preds_buf = [CardPredRef::EMPTY; CARD_MAX_PREDS];
    for (i, slot) in preds_buf.iter_mut().take(np).enumerate() {
        *slot = q.pred(i);
    }
    let preds = &preds_buf[..np];

    let mut out = CardEstBuf {
        total_live_rows: total_live_rows as f64,
        g_total: total_granules as f64,
        has_uncovered_quals: q.has_uncovered() || raw_npreds > np,
        npreds: np,
        ..CardEstBuf::default()
    };

    // Step 1: Partition window pruning
    let rows_part: f64 = if nparts == 0 {
        n_rows
    } else {
        (0..nparts)
            .filter_map(|i| s.part(i))
            .map(|pe| part_fraction(q, pe) * (pe.rows as f64))
            .sum()
    };
    let s_part = clamp01(rows_part / n_rows);
    let mut zero = rows_part == 0.0 && !s.has_l0() && nparts > 0;

    // Step 2: Single-predicate selectivity via leaf MCV / 16-bucket histogram / range
    let mut scratch = [0u64; PRED_VALS_SCRATCH];
    let mut scratch_used = 0usize;
    let mut pvs: [PredVals<'_>; CARD_MAX_PREDS] =
        [const { PredVals::Borrowed(&[]) }; CARD_MAX_PREDS];
    let mut sg = [Single::default(); CARD_MAX_PREDS];
    for i in 0..np {
        pvs[i] = prepare_pred_vals(&preds[i], &mut scratch, &mut scratch_used);
        sg[i] = single_of(s, &preds[i], pvs[i].as_slice(&scratch));
    }

    let mut prod = 1.0;
    let mut min_sel = 1.0f64;
    let mut conf = 1.0f64;
    for (p, single) in preds.iter().zip(sg[..np].iter()) {
        zero |= single.exact_zero;
        prod *= single.sel;
        let eq_guessed = matches!(p.kind, CardPredKind::Eq | CardPredKind::In)
            && s.col(p.col as usize)
                .is_some_and(|c| (c.flags() & CSTAT_HAS_MCV) == 0);
        if !eq_guessed {
            min_sel = min_sel.min(single.sel);
        }
        conf = conf.min(single.conf);
        out.used_scope_l2 |= p.kind == CardPredKind::ScopeIn && single.conf == 1.0;
    }
    out.confidence = conf;

    if zero {
        out.exact_zero = true;
        out.est_rows = 1.0;
        out.selectivity = (1.0 / n_rows).max(MIN_SELECTIVITY);
        out.confidence = 1.0;
        return out;
    }

    // Step 3: Joint sample over up to 64 sampled granules with sqrt-dampened conjunction
    let (mut s_joint, frac_gran) = if np == 0 {
        (s_part, s_part)
    } else if n_sample > 0 {
        let mut num = 0.0;
        let mut den = 0.0;
        let mut wsurv = 0.0;
        let mut wall = 0.0;
        let mut kept = 0.0;
        let mut dec = [0.0f64; CARD_MAX_PREDS];
        let mut pj = [0.0f64; CARD_MAX_PREDS];
        let ncols = s.ncols();

        for g in 0..n_sample {
            let sgr = s.sample(g);
            let w = f64::from(sgr.weight);
            let rows = f64::from(sgr.nrows) * w;
            let mut pg = s
                .part(sgr.part_idx as usize)
                .map_or(1.0, |pe| part_fraction(q, pe));

            for i in 0..np {
                if pg <= 0.0 {
                    break;
                }
                let pr = &preds[i];
                let (p_i, has_zone, z) =
                    eval_sample_pred(s, pr, pvs[i].as_slice(&scratch), sg[i].sel, g, sgr.nrows);
                pj[i] = p_i;
                if p_i > 0.0
                    && matches!(pr.kind, CardPredKind::Eq | CardPredKind::In)
                    && !pr.is_hash
                    && !pr.unknown_len
                    && has_zone
                    && z.min != z.max
                {
                    out.shared[i] = true;
                }
                if p_i <= 0.0 {
                    pg = 0.0;
                }
            }

            let mut hit = 1.0;
            if pg > 0.0 {
                pg *= joint_backoff(s, preds, &pj[..np]);
                for (i, pr) in preds.iter().enumerate() {
                    if pr.kind == CardPredKind::In
                        && pr.unknown_len
                        && let Some(cs) = s.col(pr.col as usize)
                    {
                        let z = s.zone(pr.col as usize, g);
                        hit *= param_list_hit(cs, z, u32::from(sgr.nrows));
                    }
                    if pr.kind != CardPredKind::ScopeIn && (pr.col as usize) < ncols {
                        let z = s.zone(pr.col as usize, g);
                        if zone_decides(pr, z, u32::from(sgr.nrows)) {
                            dec[i] += rows * hit;
                        }
                    }
                }
            }
            if pg > 0.0 {
                kept += rows * hit;
                wsurv += w * hit;
            }
            num += rows * pg;
            den += rows;
            wall += w;
        }

        let sj = if den > 0.0 { num / den } else { 1.0 };
        let fg = if wall > 0.0 { wsurv / wall } else { 1.0 };
        for (dst, &d) in out.decided[..np].iter_mut().zip(dec[..np].iter()) {
            *dst = if kept > 0.0 { d / kept } else { 0.0 };
        }
        if sj == 0.0 && sample_full {
            out.exact_zero = true;
            out.est_rows = 1.0;
            out.selectivity = (1.0 / n_rows).max(MIN_SELECTIVITY);
            out.confidence = 1.0;
            return out;
        }
        // Step 4: Bounds clamping
        let mut bounded = sj.min(min_sel.min(s_part));
        let single_hist_range = np == 1
            && preds[0].kind == CardPredKind::Range
            && fg >= 1.0 - 1e-9
            && s.col(preds[0].col as usize)
                .is_some_and(|c| (c.flags() & CSTAT_HAS_HIST) != 0);
        if !sample_full || (np == 1 && (preds[0].kind != CardPredKind::Range || single_hist_range))
        {
            bounded = bounded.max(s_part * prod);
        }
        (bounded, fg)
    } else {
        let mut fg = s_part;
        let mut p_arr = [0.0f64; CARD_MAX_PREDS];
        for i in 0..np {
            p_arr[i] = sg[i].sel;
        }
        for (pr, single) in preds.iter().zip(sg[..np].iter()) {
            if pr.kind != CardPredKind::ScopeIn
                && let Some(cs) = s.col(pr.col as usize)
                && (cs.flags() & CSTAT_HAS_RANGE) != 0
            {
                let ov = clamp01(cs.zone_overlap_ratio());
                let cand = (ov + (1.0 - ov) * clamp01(single.sel)).max(1.0 / out.g_total.max(1.0));
                fg = fg.min(cand);
            }
        }
        if np > 1 {
            out.confidence = out.confidence.min(CONF_NO_SAMPLE);
        }
        (s_part * joint_backoff(s, preds, &p_arr[..np]), fg)
    };

    s_joint = s_joint.max(1.0 / n_rows);
    out.est_rows = (s_joint * n_rows).max(1.0);
    out.selectivity = clamp01((out.est_rows / n_rows).max(MIN_SELECTIVITY));
    out.g_eff = out.g_total * s_part.min(frac_gran) * skip_factor(s, preds, &sg[..np]);

    for pr in preds {
        if pr.kind != CardPredKind::ScopeIn
            && let Some(cs) = s.col(pr.col as usize)
        {
            out.b_pred_comp += cs.avg_comp_bytes_row() * n_rows * s_part.min(frac_gran);
        }
    }
    for &col in q.payload_cols() {
        if let Some(cs) = s.col(col as usize) {
            out.b_pay_dec += cs.avg_dec_bytes_row() * out.est_rows;
        }
    }
    if let Some(lc_idx) = q.lead_col()
        && let Some(lc) = s.col(lc_idx as usize)
    {
        out.key_correlation =
            clamp01(lc.zone_monotonicity().abs() * (1.0 - clamp01(lc.zone_overlap_ratio())));
    }
    out
}

/// Four-step zero-I/O cardinality estimator (`sift_card_estimate`).
pub fn card_estimate<S: CardStatsSource, Q: CardQuerySource>(s: &S, q: &Q) -> CardEst {
    card_estimate_from(s, q).into()
}

/// Zero-allocation sampled granule survival writer (`sift_card_sample_kept`).
pub fn card_sample_kept_into<S: CardStatsSource, Q: CardQuerySource>(
    s: &S,
    q: &Q,
    out: &mut [bool],
) {
    let n_sample = s.n_sample().min(out.len());
    if n_sample == 0 {
        return;
    }
    let np = q.npreds().min(CARD_MAX_PREDS);
    let mut scratch = [0u64; PRED_VALS_SCRATCH];
    let mut scratch_used = 0usize;
    let mut preds_buf = [CardPredRef::EMPTY; CARD_MAX_PREDS];
    let mut pvs: [PredVals<'_>; CARD_MAX_PREDS] =
        [const { PredVals::Borrowed(&[]) }; CARD_MAX_PREDS];
    let mut sg = [Single::default(); CARD_MAX_PREDS];
    for i in 0..np {
        preds_buf[i] = q.pred(i);
        pvs[i] = prepare_pred_vals(&preds_buf[i], &mut scratch, &mut scratch_used);
        sg[i] = single_of(s, &preds_buf[i], pvs[i].as_slice(&scratch));
    }
    for (g, dst) in out.iter_mut().take(n_sample).enumerate() {
        let sgr = s.sample(g);
        let mut pg = s
            .part(sgr.part_idx as usize)
            .map_or(1.0, |pe| part_fraction(q, pe));
        for i in 0..np {
            if pg <= 0.0 {
                break;
            }
            let (p_i, _, _) = eval_sample_pred(
                s,
                &preds_buf[i],
                pvs[i].as_slice(&scratch),
                sg[i].sel,
                g,
                sgr.nrows,
            );
            if p_i <= 0.0 {
                pg = 0.0;
            }
        }
        *dst = pg > 0.0;
    }
}

/// Evaluates whether each sampled granule in `s` survives `q` (`sift_card_sample_kept`).
pub fn card_sample_kept<S: CardStatsSource, Q: CardQuerySource>(s: &S, q: &Q) -> Vec<bool> {
    let mut kept = vec![false; s.n_sample()];
    card_sample_kept_into(s, q, &mut kept);
    kept
}
