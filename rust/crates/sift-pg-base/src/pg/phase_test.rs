//! Test phase gate hooks ported from `postgres/test/phase.c`.

use core::ffi::c_int;

unsafe extern "C" {
    static sift_test_phase_gate: c_int;
    pub fn sift_test_hold_try(key: i64, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
}

/// Waits on the advisory lock gate `key` when `key > 0`.
pub fn test_hold(key: i64) -> Result<(), crate::pg::PgError> {
    // SAFETY: `sift_test_hold_try` is the test advisory-lock gate hook.
    crate::guard::call_host(|eb| unsafe { sift_test_hold_try(key, eb) })?;
    Ok(())
}

/// Waits at a test phase gate when `sift.test_phase_gate > 0`.
#[crate::pg::pg_entry(export, abi = "C", entry = sift_test_phase_wait)]
pub fn test_phase_wait(phase: c_int) -> Result<(), crate::pg::PgError> {
    #[cfg(target_env = "gnu")]
    const SIFT_F2_GATE_COMPACT_ROWS: c_int = 61;
    // SAFETY: `sift_test_phase_gate` is a backend GUC integer and `sift_test_hold` is the test gate hook.
    unsafe {
        if sift_test_phase_gate <= 0 {
            return Ok(());
        }
        #[cfg(target_env = "gnu")]
        if phase == SIFT_F2_GATE_COMPACT_ROWS {
            let _ = crate::pg::externs::malloc_trim(0);
        }
        crate::host_result!(sift_test_hold_try(i64::from(sift_test_phase_gate) + i64::from(phase)))?;
    }
    Ok(())
}

/// Validates a `SiftTestPhase` ID and waits at its gate.
#[crate::pg::pg_entry(export, abi = "C", entry = sift_test_phase_wait_id)]
pub fn test_phase_wait_id(phase: c_int) -> Result<(), crate::pg::PgError> {
    match phase {
        2..=74 | 81..=83 | 93 | 108..=117 | 141..=150 => test_phase_wait(phase),
        _ => Err(sift_host::SiftError::invariant(format!("unknown test phase {phase}")).into()),
    }
}
