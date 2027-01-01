use crate::abi::vec::PG_MAX_ALLOC_SIZE;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::win::datebin::{CSiftWinxSpec, CSiftWinxStats, CSiftWinxVal, SWX_LAG, SWX_LEAD};
use crate::win::partsort::CSiftAggBatch;
use crate::win::winx::{RsWinx, WinxCell, WinxKey, WinxState, sift_winx_lead_fits, winx_has_cell};
use core::mem::size_of;
use sift_host::SiftError;
pub(crate) fn create(s: &CSiftWinxSpec) -> Result<RsWinx, SiftError> {
    let funcs = s.funcs.to_vec();
    let nfuncs = funcs.len();
    let mut cell_of_func = vec![-1i32; nfuncs];
    let (mut ncells, mut has_lead, mut max_lead) = (0usize, false, 0u32);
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
    let max_pending = s.max_pending.min((PG_MAX_ALLOC_SIZE / (size_of::<WinxCell>() * ncells.max(1))) as u64);
    if has_lead && !sift_winx_lead_fits(s) {
        return Err(SiftError::limit(
            "window: LEAD looks more rows ahead than work_mem holds",
            "Raise work_mem or use a smaller LEAD offset.",
        ));
    }
    let lcap = if has_lead { (max_lead + 1) as usize } else { 0 };
    Ok(RsWinx {
        range_frame: s.range_frame,
        max_pending,
        funcs,
        st: CSiftWinxStats::default(),
        batch_filter: vec![[0; sift_vec::VEC_WORDS]; s.nfilters as usize],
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
        pspill: None,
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
    })
}
#[derive(Debug)]
pub(super) enum Step {
    Done,
    Emit,
    NeedBatch,
    CheckInterrupts,
}
pub(super) unsafe fn step(
    w: &mut RsWinx,
    batch: &CSiftAggBatch,
    cols: &[CSiftVec],
    part: &[i32],
    ord: &[i32],
    args: &[i32],
) -> Result<Step, SiftError> {
    unsafe {
        let until = w.st.rows + 1;
        while !w.eof && w.st.rows < until {
            if w.need_int_check {
                w.need_int_check = false;
                return Ok(Step::CheckInterrupts);
            }
            if w.pos == u32::from(batch.n) {
                return Ok(Step::NeedBatch);
            }
            let r = w.pos as usize;
            if !batch.mask.is_null() && (((*batch.mask.add(r >> 6)) >> (r & 63)) & 1) == 0 {
                w.pos += 1;
                continue;
            }
            let key = |&slot: &i32| RsWinx::vec_i64(&cols[slot as usize], r);
            let new_part = !w.have_prev || !RsWinx::keys_match(part.iter().map(key), &w.prev_part);
            let new_peer = if new_part { false } else { !RsWinx::keys_match(ord.iter().map(key), &w.prev_ord) };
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
                RsWinx::read_keys(part.iter().map(key), &mut w.prev_part);
            }
            if new_part || new_peer {
                RsWinx::read_keys(ord.iter().map(key), &mut w.prev_ord);
            }
            let tag = if !batch.tag.is_null() { *batch.tag.add(r) } else { w.st.rows_in };
            w.part_idx += 1;
            w.st.rows_in += 1;
            w.row_cells(r, cols, args);
            w.row_fold(r, cols, args)?;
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
            Ok(Step::Emit)
        } else {
            Ok(Step::Done)
        }
    }
}
