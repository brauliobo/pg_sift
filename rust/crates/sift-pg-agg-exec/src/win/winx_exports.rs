//! Control-flow-inverted C-ABI exports for `SiftWinx` (`src/agg/win/datebin.h`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_host::SiftError;

use crate::abi::vec::PG_MAX_ALLOC_SIZE;

use crate::win::datebin::{
    CSiftWinxBatch, CSiftWinxSpec, CSiftWinxStats, CSiftWinxVal, SWX_LAG, SWX_LEAD,
};
use crate::win::winx::{RsWinx, WinxCell, WinxKey, WinxState, sift_winx_lead_fits, winx_has_cell};

pub(crate) unsafe fn create(s: &CSiftWinxSpec) -> Result<Box<RsWinx>, SiftError> {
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
    if has_lead && !unsafe { sift_winx_lead_fits(s) } {
        return Err(SiftError::Limit {
            msg: "window: LEAD looks more rows ahead than work_mem holds".into(),
            detail: String::new(),
            hint: String::new(),
        });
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
    Ok(w)
}

/// Drops a `RsWinx` executor (`sift_rs_winx_drop`).
///
/// # Safety
/// `p` must be null or a live boxed `RsWinx`.
pub unsafe fn sift_rs_winx_drop(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was created via `Box::into_raw`.
        drop(unsafe { Box::from_raw(p.cast::<RsWinx>()) });
    }
}

/// Drops a `RsWinx` executor's Rust heap memory without closing PG `BufFile`s.
///
/// # Safety
/// `p` must be null or a live boxed `RsWinx`.
pub unsafe fn sift_rs_winx_drop_mem(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was created via `Box::into_raw`; detach `pspill` before drop.
        let mut w = unsafe { Box::from_raw(p.cast::<RsWinx>()) };
        w.pspill = ptr::null_mut();
        drop(w);
    }
}

#[derive(Debug)]
pub(crate) enum Step<'a> {
    Done,
    Emit(u64, &'a [CSiftWinxVal]),
    NeedBatch,
    CheckInterrupts,
}

pub(crate) unsafe fn step(w: &mut RsWinx) -> Result<Step<'_>, SiftError> {
    let until = w.st.rows + 1;

    while !w.eof && w.st.rows < until {
        if w.need_int_check {
            w.need_int_check = false;
            return Ok(Step::CheckInterrupts);
        }
        if w.pos == w.batch.n {
            return Ok(Step::NeedBatch);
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
        if (new_part || new_peer) && !w.flush_one(until)? {
            break;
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
        unsafe { w.row_fold(r)? };
        if w.range_frame {
            w.pend_row(tag, w.part_idx)?;
        } else {
            w.emit_row(tag, w.part_idx, true, None)?;
        }
        w.pos += 1;
    }

    if w.eof && w.st.rows < until && w.flush_one(until)? {
        while w.lcount > 0 && w.st.rows < until {
            w.lead_pop();
        }
    }
    if w.emit_ready {
        w.emit_ready = false;
        Ok(Step::Emit(w.emit_tag, &w.emit_buf))
    } else {
        Ok(Step::Done)
    }
}
