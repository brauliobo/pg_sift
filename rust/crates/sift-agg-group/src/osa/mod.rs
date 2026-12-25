//! Ordered-set (`mode`, `percentile_disc`, `percentile_cont`), hypothetical-set
//! (`rank`, `dense_rank`), and approximate T-Digest quantile aggregates.

pub mod mode;
pub mod percentile;
pub mod tdigest;

pub use mode::ModeState;
pub use percentile::{
    PercentileState, RankState, pct_cont_interpolate, pct_cont_positions, pct_disc_position,
    validate_fraction,
};
pub use tdigest::{TDIGEST_BUF_MIN, TDIGEST_DEFAULT_COMPRESSION, TDigest, TDigestCentroid};

use sift_host::SiftError;

use crate::spec::{AggCallSpec, AggKind, GroupVal};

/// Unified per-group ordered-set / approximate-quantile aggregate state.
#[derive(Clone, Debug)]
pub enum OsaState {
    Mode(ModeState),
    Percentile(PercentileState),
    Rank(RankState),
    ApproxPct {
        td: TDigest,
        fraction: f64,
        continuous: bool,
    },
}

impl OsaState {
    pub fn from_spec(spec: &AggCallSpec) -> Result<Self, SiftError> {
        match spec.kind {
            AggKind::Mode => Ok(Self::Mode(ModeState::new(spec.osa_desc))),
            AggKind::PercentileDisc => Ok(Self::Percentile(PercentileState::new(
                spec.osa_fraction.unwrap_or(0.5),
                spec.osa_desc,
                false,
            )?)),
            AggKind::PercentileCont => Ok(Self::Percentile(PercentileState::new(
                spec.osa_fraction.unwrap_or(0.5),
                spec.osa_desc,
                true,
            )?)),
            AggKind::Rank => Ok(Self::Rank(RankState::new(
                spec.hypothetical_arg.clone().unwrap_or(GroupVal::Null),
                spec.osa_desc,
                false,
            ))),
            AggKind::DenseRank => Ok(Self::Rank(RankState::new(
                spec.hypothetical_arg.clone().unwrap_or(GroupVal::Null),
                spec.osa_desc,
                true,
            ))),
            AggKind::ApproxPercentileCont => Ok(Self::ApproxPct {
                td: TDigest::new(spec.tdigest_compression),
                fraction: validate_fraction(spec.osa_fraction.unwrap_or(0.5))?,
                continuous: true,
            }),
            AggKind::ApproxPercentileDisc => Ok(Self::ApproxPct {
                td: TDigest::new(spec.tdigest_compression),
                fraction: validate_fraction(spec.osa_fraction.unwrap_or(0.5))?,
                continuous: false,
            }),
            _ => Err(SiftError::InvalidParam {
                msg: format!("{:?} is not an ordered-set aggregate", spec.kind),
            }),
        }
    }

    pub fn offer(&mut self, val: GroupVal) {
        match self {
            Self::Mode(m) => m.offer(val),
            Self::Percentile(p) => p.offer(val),
            Self::Rank(r) => r.offer(val),
            Self::ApproxPct { td, .. } => {
                if let Some(x) = val.as_f64() {
                    td.add(x);
                }
            }
        }
    }

    pub fn merge(&mut self, other: &Self) -> Result<(), SiftError> {
        match (self, other) {
            (Self::Mode(d), Self::Mode(s)) => d.merge(s),
            (Self::Percentile(d), Self::Percentile(s)) => d.merge(s),
            (Self::Rank(d), Self::Rank(s)) => d.merge(s),
            (Self::ApproxPct { td: d, .. }, Self::ApproxPct { td: s, .. }) => d.merge(s),
            _ => {
                return Err(SiftError::Invariant {
                    msg: "cannot merge mismatched OsaState variants".to_owned(),
                });
            }
        }
        Ok(())
    }

    pub fn finalize(&mut self) -> GroupVal {
        match self {
            Self::Mode(m) => m.finalize(),
            Self::Percentile(p) => p.finalize(),
            Self::Rank(r) => r.finalize(),
            Self::ApproxPct {
                td,
                fraction,
                continuous,
            } => {
                let res = if *continuous {
                    td.quantile(*fraction)
                } else {
                    td.disc(*fraction)
                };
                match res {
                    None => GroupVal::Null,
                    Some(v) => GroupVal::F64(v),
                }
            }
        }
    }
}
