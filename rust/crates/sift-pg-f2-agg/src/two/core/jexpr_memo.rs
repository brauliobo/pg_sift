use super::abi::{CTwoKeyValue, CTwoPreaggCtx, TWO_MAX_COLS, vec_cell_size};
use super::spine_emit::eval_two_jexpr;
use crate::common::err_failed;
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::preagg::scope::CSiftPreaggGroupHdr;
use core::cell::RefCell;
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_pg_agg_exec::CSiftVec;

const JEXPR_MEMO_MAX_ROW: usize = 65_536;

#[derive(Copy, Clone, Default)]
struct JexprMemoSlot {
    state: u8,
    val: CTwoKeyValue,
}

struct CtxJexprMemo {
    ctx_addr: usize,
    gcx_addr: usize,
    keys: Vec<Vec<JexprMemoSlot>>,
}

sift_pg_base::pg_backend_local! {
    static TWO_JEXPR_MEMO: RefCell<Vec<CtxJexprMemo>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn two_preagg_jexpr_memo_clear(ctx: *const CTwoPreaggCtx) {
    let addr = ctx as usize;
    TWO_JEXPR_MEMO.with(|cell| {
        if let Ok(mut list) = cell.try_borrow_mut() {
            list.retain(|e| e.ctx_addr != addr);
        }
    });
}

fn jexpr_single_lookup_row(ctx: &CTwoPreaggCtx, jidx: usize) -> Option<usize> {
    if ctx.gcx.is_null() || jidx >= ctx.sp.jexpr.len() {
        return None;
    }
    let je = &ctx.sp.jexpr[jidx];
    let nin = (je.nin.max(0) as usize).min(TWO_MAX_COLS);
    if nin == 0 {
        return None;
    }
    let d0 = je.in_dim[0];
    if d0 < 0 {
        return None;
    }
    for c in 1..nin {
        if je.in_dim[c] != d0 {
            return None;
        }
    }
    let row1 = ctx.lookup_row[d0 as usize] as usize;
    (row1 < JEXPR_MEMO_MAX_ROW).then_some(row1)
}

unsafe fn put_memo_val(v: *mut CSiftVec, n: u32, val: &CTwoKeyValue) {
    unsafe {
        let w = vec_cell_size((*v).r#type);
        ptr::copy_nonoverlapping(
            ptr::from_ref(val).cast::<u8>(),
            (*v).data.cast::<u8>().add((n as usize) * w),
            w,
        );
        *(*v).valid.add((n as usize) >> 6) |= 1u64 << (n & 63);
    }
}

pub(crate) struct EvalTwoJexprMemoArgs<'a0, 'a1, 'a2> {
    pub(crate) ctx: &'a0 mut CTwoPreaggCtx,
    pub(crate) o: &'a1 CSiftF2GranOffer,
    pub(crate) grp: &'a2 CSiftPreaggGroupHdr,
    pub(crate) key_idx: usize,
    pub(crate) jidx: usize,
    pub(crate) v: *mut CSiftVec,
    pub(crate) n: u32,
    pub(crate) typid: u32,
    pub(crate) err: *mut SiftErrBuf,
}

pub(crate) unsafe fn eval_two_jexpr_memo(
    EvalTwoJexprMemoArgs {
        ctx,
        o,
        grp,
        key_idx,
        jidx,
        v,
        n,
        typid,
        err,
    }: EvalTwoJexprMemoArgs<'_, '_, '_>,
) {
    unsafe {
        let Some(row1) = jexpr_single_lookup_row(ctx, jidx) else {
            let mut isnull = false;
            let bcx = ctx.sp.batch_cx;
            let _ = eval_two_jexpr(ctx, o, grp, jidx, bcx, v, n, typid, &mut isnull, err);
            return;
        };
        let ctx_addr = ptr::from_ref(ctx) as usize;
        let gcx_addr = ctx.gcx as usize;
        let cached = TWO_JEXPR_MEMO.with(|cell| {
            let list = cell.borrow();
            let entry = list
                .iter()
                .find(|e| e.ctx_addr == ctx_addr && e.gcx_addr == gcx_addr)?;
            let slots = entry.keys.get(key_idx)?;
            let slot = *slots.get(row1)?;
            if slot.state != 0 { Some(slot) } else { None }
        });
        if let Some(slot) = cached {
            if slot.state == 2 {
                put_memo_val(v, n, &slot.val);
            }
            return;
        }
        let mut val = CTwoKeyValue::default();
        let mut valid = [0u64; 1];
        let mut tmp_vec = *v;
        tmp_vec.data = ptr::from_mut(&mut val).cast();
        tmp_vec.valid = valid.as_mut_ptr();
        tmp_vec.len = 1;
        tmp_vec.all_valid = false;
        let mut isnull = false;
        let gcx = ctx.gcx;
        let _ = eval_two_jexpr(ctx, o, grp, jidx, gcx, &raw mut tmp_vec, 0, typid, &mut isnull, err);
        if err_failed(err) {
            return;
        }
        let is_valid = !isnull && (valid[0] & 1) != 0;
        let slot = JexprMemoSlot {
            state: if is_valid { 2 } else { 1 },
            val,
        };
        TWO_JEXPR_MEMO.with(|cell| {
            let mut list = cell.borrow_mut();
            let pos = if let Some(p) = list.iter().position(|e| e.ctx_addr == ctx_addr) {
                if list[p].gcx_addr != gcx_addr {
                    list[p] = CtxJexprMemo {
                        ctx_addr,
                        gcx_addr,
                        keys: Vec::new(),
                    };
                }
                p
            } else {
                list.push(CtxJexprMemo {
                    ctx_addr,
                    gcx_addr,
                    keys: Vec::new(),
                });
                list.len() - 1
            };
            let entry = &mut list[pos];
            if entry.keys.len() <= key_idx {
                entry.keys.resize_with(key_idx + 1, Vec::new);
            }
            let slots = &mut entry.keys[key_idx];
            if slots.len() <= row1 {
                slots.resize(row1 + 1, JexprMemoSlot::default());
            }
            slots[row1] = slot;
        });
        if is_valid {
            put_memo_val(v, n, &val);
        }
    }
}
