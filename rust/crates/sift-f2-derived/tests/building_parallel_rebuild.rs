//! Behavioral regression tests for Commit `6ebc12bf54`:
//! Parallelizing `state = building` async derived rebuilds (`aux_workers` budget,
//! `par_min = max_workers + 1` admission, `REINDEX CONCURRENTLY` building transition,
//! Scope parallel bypass, and `max_parallel_maintenance_workers = 0` serial fallback).

mod common;

use sift_f2_derived::{DerivedLedger, PartDesc};
use sift_f2_wire::caps::{SiftDerivedLinkMode, SiftDerivedState};
use sift_f2_wire::epoch_wire::SiftDerivedResumeCursor;
use sift_f2_wire::tags::{SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_DV_SETTLED};

use common::must;
