//! Live Rust `JoinHost` implementation and C-ABI entrypoints for `sift_col_api::agg_join`
//! (replaces `agg_plan_join_{common,a,b,c,dim_guard,raise_order}.c`).

pub(crate) mod exports;
pub(crate) mod ext_a;
pub(crate) mod ext_b;
pub(crate) mod ext_c;
pub(crate) mod ext_dg;
pub(crate) mod ext_ro;
pub(crate) mod pg_ops;

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_api::agg_join::host::JoinHost;
use sift_col_api::agg_join::run_entry;
use sift_host::SiftError;

pub(crate) use ext_b::{cb_mutate_pair_var, cb_mutate_unnulled};
pub(crate) use ext_c::{cb_mutate_strip_covered, cb_mutate_subst_values, cb_walk_subplan_may_vary};
pub(crate) use ext_dg::cb_mutate_subst_vars;
pub(crate) use ext_ro::cb_mutate_pgexpr_fact_var;

/// Shared generic PG AST/Path callback type (still used by `plan_rewrites_ffi`).
pub type PgCb = unsafe extern "C" fn(
    ctx: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;

/// Optional module-local extension callback type (still used by `plan_rewrites_ffi`).
pub type PgExtCb = unsafe extern "C" fn(
    ctx: *mut c_void,
    op: u32,
    a: u64,
    b: u64,
    c: c_int,
    in_u64: *const u64,
    n_u64: c_int,
    in_i32: *const i32,
    n_i32: c_int,
    io_u8: *mut u8,
    n_u8: c_int,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus;

/// Calls an extension callback with its slices as `(ptr, len)` pairs.
///
/// # Safety
/// `cb` must be a valid `SIFT_HOST_TRY`-wrapped C callback for `ctx`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn invoke_ext(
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
        pg_ops::handle_pg(op, a, b, c)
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
            121..=125 => ext_a::handle_rels_ext(op, a, b, c),
            160..=169 => ext_a::handle_period_ext(self.ctx, op, a, b, c, in_u64),
            180..=191 => ext_b::handle_pairs_ext(op, a, b, c, in_u64),
            200..=212 => ext_c::handle_seed_ext(op, a, b, c, in_u64),
            220..=226 => ext_a::handle_td_ext(op, a, b, c, in_u64, in_i32, io_u8),
            240..=255 => ext_ro::handle_ro_ext(op, a, b, c, in_u64),
            260..=269 => ext_b::handle_jp_ext(op, a, b, c, in_u64, in_i32),
            280..=288 => ext_dg::handle_dg_ext(op, a, b, c, in_u64, in_i32, io_u8),
            300..=307 => ext_c::handle_er_ext(op, a, b, c, in_u64, in_i32),
            _ => pg_ops::handle_shared_ext(self.ctx, op, a, b, c, in_u64, in_i32),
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

pub(crate) fn call_join(entry: u32, args: &[u64]) -> Result<u64, SiftError> {
    let mut ov = [0u64; 1];
    run_join(entry, args, &mut ov)?;
    Ok(ov[0])
}
