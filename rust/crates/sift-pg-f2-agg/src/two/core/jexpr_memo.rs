use super::abi::{
    CTwoKeyValue, CTwoPreaggCtx, TWO_MAX_AGGS, TWO_MAX_COLS, TWO_MAX_KEYS, TWO_STAR_MAX_DIMS,
    TWO_SVEC_BOOL, TWO_SVEC_I32, TWO_SVEC_STRVIEW, vec_cell_size,
};
use super::comp::{sift_two_payload_equal, two_preagg_lookup_init_mult, two_preagg_lookup_next};
use super::spine_emit::eval_two_jexpr;
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::preagg::scope::CSiftPreaggGroupHdr;
use core::cell::RefCell;
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_plan::plan::abi::star::CSiftStarDim;
use sift_pg_base::guard::opt_slice;

const JEXPR_MEMO_MAX_ROW: usize = 65_536;
const LOOKUP_DEDUP_MAX_ROWS: usize = 65_536;

#[derive(Copy, Clone, Default)]
struct JexprMemoSlot {
    state: u8,
    val: CTwoKeyValue,
}

struct LookupDedupTable {
    dim_ptr: usize,
    pay_mask: u32,
    done: Vec<u8>,
    dedup_next: Vec<u32>,
    dedup_mult: Vec<u32>,
}

impl LookupDedupTable {
    fn new(dim_ptr: usize, pay_mask: u32, nrows: usize) -> Self {
        let len = nrows + 1;
        Self {
            dim_ptr,
            pay_mask,
            done: vec![0u8; len],
            dedup_next: vec![0u32; len],
            dedup_mult: vec![0u32; len],
        }
    }

    unsafe fn ensure_chain(&mut self, dim: &CSiftStarDim, head: u32) {
        let h = head as usize;
        if h == 0 || h >= self.done.len() || self.done[h] != 0 {
            return;
        }
        unsafe {
            let nx = opt_slice(dim.next, dim.nrows as usize);
            let pm = self.pay_mask;
            let mut chain: Vec<u32> = Vec::with_capacity(8);
            let mut cur = head;
            while cur != 0 && (cur as usize) < self.done.len() {
                chain.push(cur);
                cur = if dim.unique_keys || nx.is_empty() {
                    0
                } else {
                    nx[(cur - 1) as usize]
                };
            }
            let mut reps: Vec<u32> = Vec::with_capacity(chain.len());
            for &r in &chain {
                let mut dup_of = None;
                for &prev in &reps {
                    if pm == 0 || sift_two_payload_equal(dim, prev - 1, r - 1, pm) {
                        dup_of = Some(prev);
                        break;
                    }
                }
                if let Some(prev) = dup_of {
                    self.dedup_mult[prev as usize] += 1;
                } else {
                    reps.push(r);
                    self.dedup_mult[r as usize] = 1;
                    self.dedup_next[r as usize] = 0;
                }
                self.done[r as usize] = 1;
            }
            for w in reps.windows(2) {
                self.dedup_next[w[0] as usize] = w[1];
            }
        }
    }
}

#[derive(Copy, Clone)]
pub(crate) struct CachedAggParMeta {
    pub(crate) valid: bool,
    pub(crate) can_pre_reduce: bool,
    pub(crate) agg_op: [u8; TWO_MAX_AGGS],
    pub(crate) agg_nan: [u8; TWO_MAX_AGGS],
}

impl Default for CachedAggParMeta {
    fn default() -> Self {
        Self {
            valid: false,
            can_pre_reduce: false,
            agg_op: [0; TWO_MAX_AGGS],
            agg_nan: [0; TWO_MAX_AGGS],
        }
    }
}

pub(crate) struct CtxJexprMemo {
    ctx_addr: usize,
    gcx_addr: usize,
    keys: Vec<Vec<JexprMemoSlot>>,
    lookup_dedup: [Option<LookupDedupTable>; TWO_STAR_MAX_DIMS],
    pub(crate) fused_dist_pool: Vec<crate::two::fold::fused_dist::FusedDistGroup>,
    pub(crate) fused_dist_aggs: Vec<i32>,
    pub(crate) pre_reduce_tbl: crate::two::fold::pre_reduce::LocalAggTable,
    pub(crate) agg_par_meta: CachedAggParMeta,
}

impl CtxJexprMemo {
    fn new(ctx_addr: usize, gcx_addr: usize) -> Self {
        Self {
            ctx_addr,
            gcx_addr,
            keys: Vec::new(),
            lookup_dedup: core::array::from_fn(|_| None),
            fused_dist_pool: Vec::new(),
            fused_dist_aggs: Vec::new(),
            pre_reduce_tbl: crate::two::fold::pre_reduce::LocalAggTable::default(),
            agg_par_meta: CachedAggParMeta::default(),
        }
    }

    unsafe fn ensure_lookup_dim(
        &mut self,
        d: usize,
        dim: &CSiftStarDim,
        pay_mask: u32,
        head: u32,
    ) -> Option<&LookupDedupTable> {
        let nrows = dim.nrows as usize;
        if nrows == 0 || nrows > LOOKUP_DEDUP_MAX_ROWS || (head as usize) > nrows {
            return None;
        }
        let dim_ptr = ptr::from_ref(dim) as usize;
        let need_init = match &self.lookup_dedup[d] {
            Some(t) => t.dim_ptr != dim_ptr || t.pay_mask != pay_mask || t.done.len() != nrows + 1,
            None => true,
        };
        if need_init {
            self.lookup_dedup[d] = Some(LookupDedupTable::new(dim_ptr, pay_mask, nrows));
        }
        let tbl = self.lookup_dedup[d].as_mut()?;
        unsafe { tbl.ensure_chain(dim, head) };
        Some(tbl)
    }
}

sift_pg_base::pg_backend_local! {
    static TWO_JEXPR_MEMO: RefCell<Vec<CtxJexprMemo>> = const { RefCell::new(Vec::new()) };
}

pub(crate) struct TwoJexprMemoGuard {
    memo: Option<CtxJexprMemo>,
}

impl TwoJexprMemoGuard {
    pub(crate) const fn empty() -> Self {
        Self { memo: None }
    }

    pub(crate) fn take(ctx: &CTwoPreaggCtx) -> Self {
        let ctx_addr = ptr::from_ref(ctx) as usize;
        let gcx_addr = ctx.gcx as usize;
        let memo = TWO_JEXPR_MEMO.with(|cell| {
            let mut list = cell.borrow_mut();
            if let Some(pos) = list.iter().position(|e| e.ctx_addr == ctx_addr) {
                let mut e = list.swap_remove(pos);
                if e.gcx_addr != gcx_addr {
                    e = CtxJexprMemo::new(ctx_addr, gcx_addr);
                }
                e
            } else {
                CtxJexprMemo::new(ctx_addr, gcx_addr)
            }
        });
        Self { memo: Some(memo) }
    }

    #[inline]
    pub(crate) fn get_mut(&mut self) -> &mut CtxJexprMemo {
        match self.memo.as_mut() {
            Some(m) => m,
            None => sift_pg_base::guard::diverge_abort("TwoJexprMemoGuard::get_mut"),
        }
    }

    #[inline]
    pub(crate) fn as_mut(&mut self) -> Option<&mut CtxJexprMemo> {
        self.memo.as_mut()
    }
}

impl Drop for TwoJexprMemoGuard {
    fn drop(&mut self) {
        if let Some(memo) = self.memo.take() {
            TWO_JEXPR_MEMO.with(|cell| {
                if let Ok(mut list) = cell.try_borrow_mut() {
                    list.push(memo);
                }
            });
        }
    }
}

pub(crate) fn two_preagg_jexpr_memo_clear(ctx: *const CTwoPreaggCtx) {
    let addr = ctx as usize;
    TWO_JEXPR_MEMO.with(|cell| {
        if let Ok(mut list) = cell.try_borrow_mut() {
            list.retain(|e| e.ctx_addr != addr);
        }
    });
}

#[inline]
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

#[inline(always)]
pub(crate) unsafe fn write_key_val(v: *mut CSiftVec, n: u32, val: &CTwoKeyValue) {
    unsafe {
        let nu = n as usize;
        let vr = &mut *v;
        match vec_cell_size(vr.r#type) {
            16 => ptr::write_unaligned(vr.data.cast::<CTwoKeyValue>().add(nu), *val),
            8 => ptr::write_unaligned(vr.data.cast::<u64>().add(nu), val.words[0]),
            4 => ptr::write_unaligned(vr.data.cast::<u32>().add(nu), val.words[0] as u32),
            1 => *vr.data.cast::<u8>().add(nu) = val.words[0] as u8,
            w => sift_pg_base::guard::copy_opt(
                ptr::from_ref(val).cast::<u8>(),
                vr.data.cast::<u8>().add(nu * w),
                w,
            ),
        }
        *vr.valid.add(nu >> 6) |= 1u64 << (n & 63);
    }
}

#[inline(always)]
unsafe fn put_memo_val(v: *mut CSiftVec, n: u32, val: &CTwoKeyValue) {
    unsafe { write_key_val(v, n, val) };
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
}

pub(crate) unsafe fn eval_two_jexpr_memo_in(
    memo: &mut CtxJexprMemo,
    EvalTwoJexprMemoArgs {
        ctx,
        o,
        grp,
        key_idx,
        jidx,
        v,
        n,
        typid,
    }: EvalTwoJexprMemoArgs<'_, '_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let Some(row1) = jexpr_single_lookup_row(ctx, jidx) else {
            let mut isnull = false;
            let bcx = ctx.sp.batch_cx;
            eval_two_jexpr(ctx, o, grp, jidx, bcx, v, n, typid, &mut isnull)?;
            return Ok(());
        };
        if let Some(slots) = memo.keys.get(key_idx)
            && let Some(slot) = slots.get(row1)
            && slot.state != 0
        {
            if slot.state == 2 {
                put_memo_val(v, n, &slot.val);
            }
            return Ok(());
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
        eval_two_jexpr(
            ctx,
            o,
            grp,
            jidx,
            gcx,
            &raw mut tmp_vec,
            0,
            typid,
            &mut isnull,
        )?;
        let is_valid = !isnull && (valid[0] & 1) != 0;
        let slot = JexprMemoSlot {
            state: if is_valid { 2 } else { 1 },
            val,
        };
        if memo.keys.len() <= key_idx {
            memo.keys.resize_with(key_idx + 1, Vec::new);
        }
        let slots = &mut memo.keys[key_idx];
        if slots.len() <= row1 {
            slots.resize(row1 + 1, JexprMemoSlot::default());
        }
        slots[row1] = slot;
        if is_valid {
            put_memo_val(v, n, &val);
        }
        Ok(())
    }
}

pub(crate) unsafe fn lookup_init_mult_cached(
    memo: &mut CtxJexprMemo,
    ctx: &mut CTwoPreaggCtx,
    first: &[u32; TWO_STAR_MAX_DIMS],
) {
    unsafe {
        let ldims = if ctx.ext.is_null() {
            0
        } else {
            (*ctx.ext).lookup_dims
        };
        if ctx.sp.lookup_expand == 0 {
            ctx.lookup_mult = 1;
            let mut m = ldims;
            while m != 0 {
                let d = m.trailing_zeros() as usize;
                m &= m - 1;
                ctx.lookup_row[d] = first[d];
                ctx.lookup_dim_mult[d] = 1;
            }
            return;
        }
        let pipe = &*(*ctx.u).pipe;
        let ext = &*ctx.ext;
        ctx.lookup_mult = 1;
        let mut m = ldims;
        while m != 0 {
            let d = m.trailing_zeros() as usize;
            m &= m - 1;
            ctx.lookup_row[d] = first[d];
            if ((ctx.sp.lookup_expand >> (d as u32)) & 1) != 0 {
                let dim = &*pipe.dim[d];
                let mult = if let Some(tbl) =
                    memo.ensure_lookup_dim(d, dim, ext.lookup_group_pay[d], first[d])
                {
                    tbl.dedup_mult[first[d] as usize]
                } else {
                    two_preagg_lookup_init_mult(ctx, first);
                    return;
                };
                ctx.lookup_dim_mult[d] = mult;
                ctx.lookup_mult *= u64::from(mult);
            } else {
                ctx.lookup_dim_mult[d] = 1;
            }
        }
    }
}

pub(crate) unsafe fn lookup_next_cached(
    memo: &mut CtxJexprMemo,
    ctx: &mut CTwoPreaggCtx,
    first: &[u32; TWO_STAR_MAX_DIMS],
) -> bool {
    let expand = ctx.sp.lookup_expand;
    if expand == 0 {
        return false;
    }
    if expand.count_ones() == 1 {
        let d = expand.trailing_zeros() as usize;
        if let Some(tbl) = &memo.lookup_dedup[d] {
            let cur = ctx.lookup_row[d] as usize;
            if cur < tbl.dedup_next.len() && tbl.done[cur] != 0 {
                let nxt = tbl.dedup_next[cur];
                if nxt == 0 {
                    return false;
                }
                ctx.lookup_row[d] = nxt;
                let mult = tbl.dedup_mult[nxt as usize];
                ctx.lookup_dim_mult[d] = mult;
                ctx.lookup_mult = u64::from(mult);
                return true;
            }
        }
        return two_preagg_lookup_next(ctx, first);
    }
    let mut m = expand;
    while m != 0 {
        let d = m.trailing_zeros() as usize;
        m &= m - 1;
        let Some(tbl) = &memo.lookup_dedup[d] else {
            return two_preagg_lookup_next(ctx, first);
        };
        let cur = ctx.lookup_row[d] as usize;
        if cur >= tbl.dedup_next.len() || tbl.done[cur] == 0 {
            return two_preagg_lookup_next(ctx, first);
        }
        let nxt = tbl.dedup_next[cur];
        if nxt != 0 {
            ctx.lookup_row[d] = nxt;
            ctx.lookup_dim_mult[d] = tbl.dedup_mult[nxt as usize];
            let mut mult = 1u64;
            let mut m2 = expand;
            while m2 != 0 {
                let d2 = m2.trailing_zeros() as usize;
                m2 &= m2 - 1;
                mult *= u64::from(ctx.lookup_dim_mult[d2]);
            }
            ctx.lookup_mult = mult;
            return true;
        }
        let head = first[d] as usize;
        ctx.lookup_row[d] = first[d];
        ctx.lookup_dim_mult[d] = tbl.dedup_mult[head];
    }
    false
}

pub(crate) struct PeriodRowCache {
    rpay_mask: u32,
    cached_row: u32,
    valid: u32,
    vals: [CTwoKeyValue; TWO_MAX_KEYS],
}

impl PeriodRowCache {
    pub(crate) fn empty() -> Self {
        Self {
            rpay_mask: 0,
            cached_row: u32::MAX,
            valid: 0,
            vals: [CTwoKeyValue::default(); TWO_MAX_KEYS],
        }
    }

    pub(crate) unsafe fn new(ctx: &CTwoPreaggCtx) -> Self {
        let mut rpay_mask = 0u32;
        if ctx.range_dim >= 0 {
            let nkeys = unsafe { (*ctx.outer_spec).nkeys.max(0) as usize };
            for i in 0..nkeys.min(TWO_MAX_KEYS).min(32) {
                if ctx.rpay[i] >= 0 {
                    rpay_mask |= 1u32 << (i as u32);
                }
            }
        }
        Self {
            rpay_mask,
            cached_row: u32::MAX,
            valid: 0,
            vals: [CTwoKeyValue::default(); TWO_MAX_KEYS],
        }
    }

    #[inline]
    pub(crate) const fn active(&self) -> bool {
        self.rpay_mask != 0
    }

    pub(crate) unsafe fn write_row(&mut self, ctx: &mut CTwoPreaggCtx, n: u32) {
        if !ctx.has_period_row || self.rpay_mask == 0 {
            return;
        }
        unsafe {
            let row = ctx.period_row;
            if row != self.cached_row {
                let rdim = (*(*ctx.u).pipe).dim[ctx.range_dim as usize];
                let dr = row + 1;
                let mut valid = 0u32;
                let mut m = self.rpay_mask;
                while m != 0 {
                    let i = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let pay = ctx.rpay[i];
                    if ctx.rvec[i].r#type == TWO_SVEC_STRVIEW {
                        if let Some(sv) =
                            crate::preagg::elem_month::star_gather_str_one(rdim, pay, dr)
                        {
                            ptr::write_unaligned(
                                ptr::from_mut(&mut self.vals[i])
                                    .cast::<sift_pg_agg_exec::CSiftStrView>(),
                                sv,
                            );
                            valid |= 1u32 << (i as u32);
                        }
                    } else if let Some(bits) =
                        crate::preagg::elem_month::star_gather_bits_one(rdim, pay, dr)
                    {
                        self.vals[i].words[0] = bits;
                        valid |= 1u32 << (i as u32);
                    }
                }
                self.valid = valid;
                self.cached_row = row;
            }
            let nu = n as usize;
            let bit = 1u64 << (n & 63);
            let mut m = self.valid;
            while m != 0 {
                let i = m.trailing_zeros() as usize;
                m &= m - 1;
                let v = &mut ctx.rvec[i];
                match v.r#type {
                    TWO_SVEC_STRVIEW => {
                        ptr::write_unaligned(v.data.cast::<CTwoKeyValue>().add(nu), self.vals[i]);
                    }
                    TWO_SVEC_I32 => {
                        ptr::write_unaligned(
                            v.data.cast::<i32>().add(nu),
                            self.vals[i].words[0] as i32,
                        );
                    }
                    TWO_SVEC_BOOL => {
                        *v.data.cast::<u8>().add(nu) = u8::from(self.vals[i].words[0] != 0);
                    }
                    _ => {
                        ptr::write_unaligned(v.data.cast::<u64>().add(nu), self.vals[i].words[0]);
                    }
                }
                *ctx.rvalid[i].add(nu >> 6) |= bit;
            }
        }
    }
}
