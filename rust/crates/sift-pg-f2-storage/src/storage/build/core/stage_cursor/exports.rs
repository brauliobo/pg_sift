//! C-ABI exports for `stage_cursor.rs`.

use crate::storage::build::core::stage_cursor::*;

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_stage_cursor_open`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_cursor_open(
    p_0: *mut sift_abi::HostMemCtx,
    p_1: *const CStageSlice,
    p_2: *const CPartSpec,
    p_3: *const bool,
    p_4: u32,
    p_5: *const c_void,
    p_6: *mut sift_abi::HostBufFile,
    p_7: bool,
    p_8: *mut CStringInfoData,
) -> *mut CStageSliceCursor {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            |out, eb| {
                sift_r3_f2_stage_cursor_open(p_0, p_1, p_2, p_3, p_4, p_5, p_6, p_7, p_8, out, eb)
            },
        )
    }
}

pub unsafe fn sift_r3_f2_stage_cursor_open(
    merge_cx: *mut sift_abi::HostMemCtx,
    slice: *const CStageSlice,
    spec: *const CPartSpec,
    is_group_parent: *const bool,
    io_cap: u32,
    mem_base: *const c_void,
    spill_file: *mut sift_abi::HostBufFile,
    owns_file: bool,
    comp_scratch: *mut CStringInfoData,
    out: *mut *mut CStageSliceCursor,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        *out = stage_cursor_open_impl(
            merge_cx,
            slice,
            spec,
            is_group_parent,
            io_cap,
            mem_base,
            spill_file,
            owns_file,
            comp_scratch,
        )?;
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_stage_cursor_close`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_cursor_close(p_0: *mut CStageSliceCursor) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::f2::storage::common::pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_r3_f2_stage_cursor_close(p_0, eb)
        })
    };
}

pub unsafe fn sift_r3_f2_stage_cursor_close(
    cur: *mut CStageSliceCursor,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe { stage_cursor_close_impl(cur) })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_f2_stage_cursor_cmp_tail(
    a_ptr: *const CStageSliceCursor,
    b_ptr: *const CStageSliceCursor,
    keys_cover_order: bool,
) -> c_int {
    // SAFETY: `a_ptr` and `b_ptr` are valid cursors positioned at live rows.
    unsafe {
        let a = &*a_ptr;
        let b = &*b_ptr;
        let ra = a.row as usize;
        let rb = b.row as usize;
        let ka = slice::from_raw_parts(a.keys.add(ra).cast::<u8>().add(16), SIFT_BOUND_BYTES - 16);
        let kb = slice::from_raw_parts(b.keys.add(rb).cast::<u8>().add(16), SIFT_BOUND_BYTES - 16);
        let c = match ka.cmp(kb) {
            core::cmp::Ordering::Less => -1,
            core::cmp::Ordering::Greater => 1,
            core::cmp::Ordering::Equal => 0,
        };
        if c != 0 || keys_cover_order {
            return c;
        }
        let spec = &*a.spec;
        for k in 0..spec.nsort as usize {
            let col = *spec.sort_cols.add(k) as usize;
            let ca = &*a.cols.add(col);
            let cb = &*b.cols.add(col);
            let n1 = ca.all_null || (!ca.isnull.is_null() && *ca.isnull.add(ra));
            let n2 = cb.all_null || (!cb.isnull.is_null() && *cb.isnull.add(rb));
            let sf = *spec.sort_flags.as_ptr().add(k);
            let cmp = if n1 || n2 {
                if n1 == n2 {
                    0
                } else {
                    (if n1 { 1 } else { -1 })
                        * (if (sf & (SIFT_KEY_NULLS_FIRST as u8)) != 0 {
                            -1
                        } else {
                            1
                        })
                }
            } else {
                cursor_cmp_col(a, ra, b, rb, col)
                    * (if (sf & (SIFT_KEY_DESC as u8)) != 0 {
                        -1
                    } else {
                        1
                    })
            };
            if cmp != 0 {
                return cmp;
            }
        }
        if spec.sort_without_tid {
            0
        } else {
            let ta = *a.tid.add(ra);
            let tb = *b.tid.add(rb);
            if ta < tb {
                -1
            } else if ta > tb {
                1
            } else {
                0
            }
        }
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_stage_cursor_emit`.
pub unsafe fn sift_f2_stage_cursor_emit(
    p_0: *mut CStageSliceCursor,
    p_1: *mut CRowBuf,
    p_2: *mut CSliceStageDel,
    p_3: *mut bool,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::f2::storage::common::pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_r3_f2_stage_cursor_emit(p_0, p_1, p_2, p_3, eb)
        })
    };
}

pub unsafe fn sift_r3_f2_stage_cursor_emit(
    cur: *mut CStageSliceCursor,
    dst_rb: *mut CRowBuf,
    del_out: *mut CSliceStageDel,
    has_del_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        stage_cursor_emit_impl(cur, dst_rb, del_out, has_del_out)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_stage_cursor_advance`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_stage_cursor_advance(p_0: *mut CStageSliceCursor) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(core::ptr::null_mut(), false, |out, eb| {
            sift_r3_f2_stage_cursor_advance(p_0, out, eb)
        })
    }
}

pub unsafe fn sift_r3_f2_stage_cursor_advance(
    cur_ptr: *mut CStageSliceCursor,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let cur = &mut *cur_ptr;
        cur.row += 1;
        if cur.row < cur.chunk_nrows {
            cursor_set_key_prefix(cur);
            *ok_out = true;
            return Ok(());
        }
        *ok_out = load_chunk(cur)?;
        Ok(())
    })
}
