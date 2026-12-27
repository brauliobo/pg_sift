//! C-ABI shim for `sift_agg_vexpr::late_gates` (`src/agg/unnest/late.c`).

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_vexpr::ast_host::PgPtr;
use sift_agg_vexpr::late_gates::{GateKind, GateNode, LateGateHost, gates_late};
use sift_host::SiftError;

use crate::guard::opt_slice;
use crate::plan::common::write_opt;

pub type CLateGateCb = unsafe extern "C" fn(
    *mut c_void,
    u32,
    u64,
    u64,
    c_int,
    *mut u64,
    *mut SiftErrBuf,
) -> SiftStatus;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u32)]
enum LateGatesOp {
    OpNode = 0,
    OpReadsLate = 1,
    OpReadsForeign = 2,
}

const KINDS: [GateKind; 7] = [
    GateKind::Other,
    GateKind::LateralCase,
    GateKind::Case,
    GateKind::FirstAlways,
    GateKind::Opaque,
    GateKind::RowCompare,
    GateKind::Json,
];

struct PgLateGates {
    cb: CLateGateCb,
    ctx: *mut c_void,
}

impl PgLateGates {
    fn call(&mut self, op: u32, n: PgPtr) -> Result<[u64; 3], SiftError> {
        let mut out = [0u64; 3];
        unsafe {
            // SAFETY: the C callback wraps PG calls in `SIFT_HOST_TRY` and writes <= 3 words.
            sift_pg_base::host_result!((self.cb)(self.ctx, op, n, 0, 0, out.as_mut_ptr()))
        }?;
        Ok(out)
    }
}

impl LateGateHost for PgLateGates {
    type Err = SiftError;

    fn node(&mut self, n: PgPtr) -> Result<GateNode, SiftError> {
        let [kind, kids, len] = self.call(LateGatesOp::OpNode as u32, n)?;
        // SAFETY: `LateGatesOp::OpNode as u32` returns a palloc'd array of `len` words that outlives this call.
        let kids = unsafe { opt_slice(kids as usize as *const u64, len as usize) }.to_vec();
        Ok(GateNode {
            kind: KINDS[kind as usize],
            kids,
        })
    }

    fn reads_late(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        Ok(self.call(LateGatesOp::OpReadsLate as u32, n)?[0] != 0)
    }

    fn reads_foreign(&mut self, n: PgPtr) -> Result<bool, SiftError> {
        Ok(self.call(LateGatesOp::OpReadsForeign as u32, n)?[0] != 0)
    }
}

/// Whether a short-circuit of `n` gates a late element read (`src/agg/unnest/late.c`).
///
/// # Safety
/// `cb` must accept `ctx`; `gates` must be null or writable.
pub unsafe fn sift_rs_late_gates(
    n: *const c_void,
    ctx: *mut c_void,
    cb: CLateGateCb,
    gates: *mut bool,
) -> Result<(), SiftError> {
    let found = gates_late(&mut PgLateGates { cb, ctx }, n as PgPtr)?;
    // SAFETY: `gates` is null or writable per the function contract.
    unsafe { write_opt(gates, found) };
    Ok(())
}
