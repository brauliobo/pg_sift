//! Control-flow-inverted C-ABI exports for `SiftWinx` (`src/agg/win/datebin.h`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::flip5_agg_exec::PG_MAX_ALLOC_SIZE;

use super::set_err;
use super::win_datebin::{
    CSiftWinxBatch, CSiftWinxSpec, CSiftWinxStats, CSiftWinxVal, SWX_LAG, SWX_LEAD,
};
use super::win_winx::{
    RsWinx, WINX_STEP_CHECK_INT, WINX_STEP_DONE, WINX_STEP_EMIT, WINX_STEP_ERR,
    WINX_STEP_NEED_BATCH, WinxCell, WinxKey, WinxState, sift_winx_lead_fits, winx_has_cell,
};

/// Creates a `RsWinx` executor (`sift_rs_winx_create`).
///
/// # Safety
/// `spec` and `out_ptr` must be valid; `err` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_winx_create(
    spec: *const CSiftWinxSpec,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `spec` and `spec.func` are valid.
    let s = unsafe { &*spec };
    // SAFETY: `s.func` covers `s.nfuncs`.
    let funcs = unsafe { slice::from_raw_parts(s.func, s.nfuncs as usize) }.to_vec();
    let nfuncs = funcs.len();
    let mut cell_of_func = vec![-1i32; nfuncs];
    let mut ncells = 0usize;
    let mut has_lead = false;
    let mut max_lead = 0u32;
    let mut fs = Vec::with_capacity(nfuncs);
    for (f, fn_spec) in funcs.iter().enumerate() {
        let mut state = WinxState::default();
        if winx_has_cell(fn_spec.kind) {
            cell_of_func[f] = ncells as i32;
            ncells += 1;
        }
        if fn_spec.kind == SWX_LAG && fn_spec.offset > 0 {
            state.ring = vec![WinxCell::default(); fn_spec.offset as usize];
        }
        if fn_spec.kind == SWX_LEAD {
            has_lead = true;
            max_lead = max_lead.max(fn_spec.offset);
        }
        fs.push(state);
    }
    let max_pending = s
        .max_pending
        .min((PG_MAX_ALLOC_SIZE / (size_of::<WinxCell>() * ncells.max(1))) as u64);
    // SAFETY: `spec` is valid.
    if has_lead && !unsafe { sift_winx_lead_fits(spec) } {
        // SAFETY: `err` is valid or null.
        set_err(
            err,
            SiftStatus::ErrLimit,
            "window: LEAD looks more rows ahead than work_mem holds",
        );
        return SiftStatus::ErrLimit;
    }
    let lcap = if has_lead { (max_lead + 1) as usize } else { 0 };
    let mut w = Box::new(RsWinx {
        n_part: s.n_part as usize,
        n_ord: s.n_ord as usize,
        range_frame: s.range_frame,
        max_pending,
        funcs,
        st: CSiftWinxStats::default(),
        batch_part: vec![ptr::null(); s.n_part as usize],
        batch_ord: vec![ptr::null(); s.n_ord as usize],
        batch_arg: vec![ptr::null(); nfuncs],
        batch_filter: vec![ptr::null(); s.nfilters as usize],
        batch: CSiftWinxBatch {
            n: 0,
            part: ptr::null_mut(),
            ord: ptr::null_mut(),
            arg: ptr::null_mut(),
            filter: ptr::null_mut(),
            tag: ptr::null(),
            mask: ptr::null(),
        },
        pos: 0,
        eof: false,
        have_prev: false,
        prev_part: vec![WinxKey::default(); s.n_part as usize],
        prev_ord: vec![WinxKey::default(); s.n_ord as usize],
        part_idx: 0,
        rank: 0,
        dense: 0,
        fs,
        ncells,
        cell_of_func,
        has_lead,
        ptag: Vec::new(),
        pnum: Vec::new(),
        pcells: Vec::new(),
        npend: 0,
        pnext: 0,
        spill_rewound: false,
        pspill: ptr::null_mut(),
        nspilled: 0,
        lcap,
        lhead: 0,
        lcount: 0,
        ltag: vec![0; lcap],
        lres: vec![CSiftWinxVal::default(); lcap * nfuncs],
        lcells: vec![WinxCell::default(); lcap * ncells.max(1)],
        cells: vec![WinxCell::default(); ncells.max(1)],
        res: vec![CSiftWinxVal::default(); nfuncs],
        emit_ready: false,
        emit_tag: 0,
        emit_buf: vec![CSiftWinxVal::default(); nfuncs],
        need_int_check: false,
    });
    w.batch.part = w.batch_part.as_mut_ptr();
    w.batch.ord = w.batch_ord.as_mut_ptr();
    w.batch.arg = w.batch_arg.as_mut_ptr();
    w.batch.filter = w.batch_filter.as_mut_ptr();
    // SAFETY: `out_ptr` is writable.
    unsafe { *out_ptr = Box::into_raw(w).cast() };
    SiftStatus::Ok
}

/// Drops a `RsWinx` executor (`sift_rs_winx_drop`).
///
/// # Safety
/// `p` must be null or returned by `sift_rs_winx_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_winx_drop(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was created via `Box::into_raw`.
        drop(unsafe { Box::from_raw(p.cast::<RsWinx>()) });
    }
}

/// Drops a `RsWinx` executor's Rust heap memory without closing PG `BufFile`s.
///
/// # Safety
/// `p` must be null or returned by `sift_rs_winx_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_winx_drop_mem(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was created via `Box::into_raw`; detach `pspill` before drop.
        let mut w = unsafe { Box::from_raw(p.cast::<RsWinx>()) };
        w.pspill = ptr::null_mut();
        drop(w);
    }
}

/// Returns mutable pointer to the batch descriptor for C `next()` callback (`sift_rs_winx_batch_ptr`).
///
/// # Safety
/// `p` must be a valid `RsWinx` handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_winx_batch_ptr(p: *mut c_void) -> *mut CSiftWinxBatch {
    // SAFETY: `p` is valid.
    let w = unsafe { &mut *p.cast::<RsWinx>() };
    w.batch.n = 0;
    w.pos = 0;
    &mut w.batch
}

/// Marks the source as EOF after `next()` returns false (`sift_rs_winx_set_eof`).
///
/// # Safety
/// `p` must be a valid `RsWinx` handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_winx_set_eof(p: *mut c_void) {
    // SAFETY: `p` is valid.
    unsafe { (*p.cast::<RsWinx>()).eof = true };
}

/// Advances `RsWinx` until one row is emitted, a batch is needed, or EOF (`sift_rs_winx_step`).
///
/// # Safety
/// `p`, `tag_out`, `res_out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_winx_step(
    p: *mut c_void,
    tag_out: *mut u64,
    res_out: *mut *const CSiftWinxVal,
    err: *mut SiftErrBuf,
) -> i32 {
    // SAFETY: `p` is valid.
    let w = unsafe { &mut *p.cast::<RsWinx>() };
    let until = w.st.rows + 1;

    while !w.eof && w.st.rows < until {
        if w.need_int_check {
            w.need_int_check = false;
            return WINX_STEP_CHECK_INT;
        }
        if w.pos == w.batch.n {
            return WINX_STEP_NEED_BATCH;
        }
        let r = w.pos as usize;
        if !w.batch.mask.is_null()
            // SAFETY: `w.batch.mask` covers word `r >> 6`.
            && ((unsafe { *w.batch.mask.add(r >> 6) } >> (r & 63)) & 1) == 0
        {
            w.pos += 1;
            continue;
        }
        let new_part = !w.have_prev
            // SAFETY: `w.batch_part` covers `r`.
            || !unsafe { RsWinx::keys_match(&w.batch_part[..w.n_part], &w.prev_part, r) };
        let new_peer = if new_part {
            false
        } else {
            // SAFETY: `w.batch_ord` covers `r`.
            !unsafe { RsWinx::keys_match(&w.batch_ord[..w.n_ord], &w.prev_ord, r) }
        };
        if new_part || new_peer {
            match w.flush_one(until, err) {
                Ok(true) => {}
                Ok(false) => break,
                Err(()) => return WINX_STEP_ERR,
            }
        }
        if new_part {
            while w.lcount > 0 && w.st.rows < until {
                w.lead_pop();
            }
            if w.lcount > 0 || w.st.rows == until {
                break;
            }
            w.new_partition();
        } else if new_peer {
            w.rank = w.part_idx + 1;
            w.dense += 1;
        }
        w.have_prev = true;
        if new_part {
            // SAFETY: reads partition keys at `r`.
            unsafe { RsWinx::read_keys(&w.batch_part[..w.n_part], &mut w.prev_part, r) };
        }
        if new_part || new_peer {
            // SAFETY: reads order keys at `r`.
            unsafe { RsWinx::read_keys(&w.batch_ord[..w.n_ord], &mut w.prev_ord, r) };
        }
        let tag = if !w.batch.tag.is_null() {
            // SAFETY: `w.batch.tag` covers `r`.
            unsafe { *w.batch.tag.add(r) }
        } else {
            w.st.rows_in
        };
        w.part_idx += 1;
        w.st.rows_in += 1;
        // SAFETY: extracts LAG/LEAD cells and folds row `r`.
        unsafe { w.row_cells(r) };
        // SAFETY: folds row `r`.
        if unsafe { w.row_fold(r, err) }.is_err() {
            return WINX_STEP_ERR;
        }
        if w.range_frame {
            if w.pend_row(tag, w.part_idx, err).is_err() {
                return WINX_STEP_ERR;
            }
        } else if w.emit_row(tag, w.part_idx, true, None, err).is_err() {
            return WINX_STEP_ERR;
        }
        w.pos += 1;
    }

    if w.eof && w.st.rows < until {
        match w.flush_one(until, err) {
            Ok(true) => {
                while w.lcount > 0 && w.st.rows < until {
                    w.lead_pop();
                }
            }
            Ok(false) => {}
            Err(()) => return WINX_STEP_ERR,
        }
    }

    if w.emit_ready {
        w.emit_ready = false;
        // SAFETY: `tag_out` and `res_out` are writable.
        unsafe {
            *tag_out = w.emit_tag;
            *res_out = w.emit_buf.as_ptr();
        }
        WINX_STEP_EMIT
    } else {
        WINX_STEP_DONE
    }
}

/// Returns pointer to `SiftWinxStats` (`sift_winx_stats`).
///
/// # Safety
/// `p` must be a valid `RsWinx` handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_winx_stats(p: *const c_void) -> *const CSiftWinxStats {
    // SAFETY: `p` is valid.
    unsafe { &(*p.cast::<RsWinx>()).st }
}
