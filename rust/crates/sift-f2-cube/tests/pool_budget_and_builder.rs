#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::TestLz4Host;
use sift_alloc::BudgetClass;
use sift_f2_cube::SiftMeasMask;
use sift_f2_cube::pool::BLCKSZ;
use sift_f2_cube::shape::USECS_PER_DAY;
