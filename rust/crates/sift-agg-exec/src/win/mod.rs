//! Pollable `SiftWindowEngine` (`src/agg/window.c`, `src/agg/win/{runner,frame,func,partsort,spill,datebin}.c`).
//!
//! Streaming partition-by-partition window function engine supporting:
//! - Ranking: `ROW_NUMBER`, `RANK`, `DENSE_RANK`, `NTILE`, `PERCENT_RANK`, `CUME_DIST`
//! - Navigation: `LAG`, `LEAD`, `FIRST_VALUE`, `LAST_VALUE`, `NTH_VALUE`
//! - Rolling frames: `ROWS`, `RANGE`, `GROUPS` with `UNBOUNDED`/`OFFSET`/`CURRENT ROW` bounds
//!   and `EXCLUDE CURRENT ROW` / `GROUP` / `TIES`
//! - Aggregates: `COUNT(*)`, `COUNT`, `SUM`, `AVG`, `MIN`, `MAX` + per-function `FILTER`
//! - Modes: `Window`, `DistinctFirst`, `DistinctLast`
//! - Top-K run condition early partition stop (`ROW_NUMBER`/`RANK`/`DENSE_RANK <= K`)
//! - Optional `partsort` + spill (`PartSort`), optional `date_bin` key derivation.

pub mod carry;
pub mod datebin;
pub mod frame_math;
pub mod plan_helpers;
pub mod regroup;
pub mod spill_codec;
