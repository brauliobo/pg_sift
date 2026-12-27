//! Live Rust `JoinHost` implementation and C-ABI entrypoints for `sift_col_api::agg_join`
//! (replaces `agg_plan_join_{common,a,b,c,dim_guard,raise_order}.c`).

pub use sift_pg_agg_abi::sys::shm_agg_join::PgCb;
pub use sift_pg_agg_abi::sys::shm_agg_join::PgExtCb;
pub mod exports;
pub mod ext;
pub(crate) mod pg;

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_api::agg_join::host::JoinHost;
use sift_col_api::agg_join::run_entry;
use sift_host::SiftError;

/// Calls an extension callback with its slices as `(ptr, len)` pairs.
///
/// # Safety
/// `cb` must be a valid `SIFT_HOST_TRY`-wrapped C callback for `ctx`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn invoke_ext(
    cb: PgExtCb,
    ctx: *mut c_void,
    (op, a, b, c): (u32, u64, u64, c_int),
    in_u64: &[u64],
    in_i32: &[i32],
    io_u8: &mut [u8],
    out: &mut [u64; 4],
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let (n_u64, n_i32, n_u8) = (
        in_u64.len() as c_int,
        in_i32.len() as c_int,
        io_u8.len() as c_int,
    );
    let (in_u64, in_i32, io_u8, out) = (
        in_u64.as_ptr(),
        in_i32.as_ptr(),
        io_u8.as_mut_ptr(),
        out.as_mut_ptr(),
    );
    // SAFETY: caller upholds the callback contract; every length matches its slice.
    unsafe {
        cb(
            ctx, op, a, b, c, in_u64, n_u64, in_i32, n_i32, io_u8, n_u8, out, eb,
        )
    }
}

/// Optional callback context carried across `sift_col_api::agg_join::run_entry`.
#[derive(Copy, Clone)]
pub(crate) enum JoinExtCtx {
    None,
    ForClauseC {
        fn_ptr: u64,
        arg: u64,
    },
    ForClauseRs {
        fn_ptr: fn(u64, *mut c_void) -> Result<bool, SiftError>,
        arg: *mut c_void,
    },
    PeriodPlaceRs {
        fn_ptr: fn(u64, u64, u64) -> Result<bool, SiftError>,
    },
}

/// Rust-native `JoinHost` backed directly by `src/host_pg/agg_plan_pg_join.c` leaves,
/// direct `#[repr(C)]` Sift struct reads/writes, and direct Rust planner/cost calls.
pub(crate) struct PgJoinHost {
    pub ctx: JoinExtCtx,
}

impl JoinHost for PgJoinHost {
    type Error = SiftError;

    fn pg(&self, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], Self::Error> {
        crate::shm::agg_join::pg::handle_pg(op, a, b, c)
    }

    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        in_u64: &[u64],
        in_i32: &[i32],
        io_u8: &mut [u8],
    ) -> Result<[u64; 4], Self::Error> {
        match op {
            121..=125 => crate::shm::agg_join::ext::rels::handle_rels_ext(op, a, b, c),
            160..=169 => {
                crate::shm::agg_join::ext::rels::handle_period_ext(self.ctx, op, a, b, c, in_u64)
            }
            180..=191 => crate::shm::agg_join::ext::pairs::handle_pairs_ext(op, a, b, c, in_u64),
            200..=212 => crate::shm::agg_join::ext::seed::handle_seed_ext(op, a, b, c, in_u64),
            220..=226 => {
                crate::shm::agg_join::ext::rels::handle_td_ext(op, a, b, c, in_u64, in_i32, io_u8)
            }
            240..=255 => crate::shm::agg_join::ext::ro::handle_ro_ext(op, a, b, c, in_u64),
            260..=269 => {
                crate::shm::agg_join::ext::pairs::handle_jp_ext(op, a, b, c, in_u64, in_i32)
            }
            280..=288 => {
                crate::shm::agg_join::ext::dg::handle_dg_ext(op, a, b, c, in_u64, in_i32, io_u8)
            }
            300..=307 => {
                crate::shm::agg_join::ext::seed::handle_er_ext(op, a, b, c, in_u64, in_i32)
            }
            _ => crate::shm::agg_join::pg::handle_shared_ext(self.ctx, op, a, b, c, in_u64, in_i32),
        }
    }
}

pub(crate) fn run_join_ctx(
    entry: u32,
    ctx: JoinExtCtx,
    args: &[u64],
    out: &mut [u64],
) -> Result<(), SiftError> {
    let host = PgJoinHost { ctx };
    run_entry(&host, entry, args, out)
}

pub(crate) fn run_join(entry: u32, args: &[u64], out: &mut [u64]) -> Result<(), SiftError> {
    run_join_ctx(entry, JoinExtCtx::None, args, out)
}

pub fn call_join(entry: u32, args: &[u64]) -> Result<u64, SiftError> {
    let mut ov = [0u64; 1];
    run_join(entry, args, &mut ov)?;
    Ok(ov[0])
}
