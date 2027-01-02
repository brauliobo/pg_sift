use crate::cube::abi::{Section, SectionRead};
use crate::f2::cube::abi::{
    PG_MAX_ALLOC_SIZE, SIFT_MEM_POOL_MAX_INLINE, SIFT_SCOPE_POOL_BLK, SIFT_SCOPE_SPILL_BLK, SIFT_SCOPE_SPILL_SLOTS,
    SiftScopePoolBudgetC, SiftScopePoolC, SiftScopePoolRefC, SiftScopeSectionC, StringInfoDataC,
    sift_f2a_mcxt_mem_allocated, sift_f2a_phase_visit_pool, sift_f2a_temp_file_limit,
};
use crate::f2::cube::out::ScopeOut;
use crate::f2::cube::spill::Spill;
use crate::f2::cube::{palloc, palloc_in, pfree, regrow_in};
use crate::scope::store::chunk::tree_types::CScopeChunkReader;
use crate::scope::store::spill_handoff::CSiftHandoffReader;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftStatus};
use sift_f2_scope_store::delta_journal::{SIFT_SCOPE_POOL_MAX_INLINE, scpool_clamp_inline_limit};
use sift_host::SiftError;
use sift_pg_base::pg::PgBytes;
const _: () = assert!(SIFT_SCOPE_POOL_MAX_INLINE == SIFT_MEM_POOL_MAX_INLINE);
pub mod sort;
use sift_abi::pg::BLCKSZ;
pub(in crate::cube) use sort::sift_rs_f2a_scsort_put;
pub(crate) use sort::{
    sift_rs_f2a_scope_sections_equal, sift_rs_f2a_scpool_append_section, sift_rs_f2a_scsort_finish, sift_scpool_close,
    sift_scpool_find_source, sift_scpool_section, sift_scsort_close, sift_scsort_init,
};
#[inline]
const fn spill_room(limit: u64) -> u64 {
    limit.saturating_sub(BLCKSZ as u64)
}
pub fn sift_scpool_read_slots(limit: u64, blk: u32) -> u32 {
    let blks = spill_room(limit) / u64::from(blk);
    let usable = blks.saturating_sub(1);
    u64::from(SIFT_SCOPE_SPILL_SLOTS).min(usable) as u32
}
fn pool_next_cap(buf: &StringInfoDataC, len: u64) -> u64 {
    let need = (buf.len as u64) + len + 1;
    let cap = (buf.maxlen.max(1024)) as u64;
    let max_alloc = PG_MAX_ALLOC_SIZE as u64;
    if need <= cap {
        return cap;
    }
    if need >= max_alloc {
        return max_alloc;
    }
    let ratio = (need - 1) / cap;
    let shift = 64 - ratio.leading_zeros();
    if shift >= 30 || cap > (max_alloc >> shift) {
        return max_alloc;
    }
    cap << shift
}
fn pool_budget_live(budget: &SiftScopePoolBudgetC) -> u64 {
    let live = if !budget.live_cx.is_null() {
        unsafe { sift_f2a_mcxt_mem_allocated(sift_pg_base::pg::context(budget.live_cx), true) as u64 }
    } else {
        0
    };
    budget.used.max(live)
}
fn pool_budget_charge(p: &mut SiftScopePoolC, want_cap: u64) -> bool {
    if p.shared.is_null() || want_cap <= p.shared_held {
        return true;
    }
    let shared = unsafe { &mut *p.shared };
    let delta = want_cap - p.shared_held;
    let cur = pool_budget_live(shared);
    if delta > shared.limit || cur > shared.limit - delta {
        return false;
    }
    shared.used += delta;
    p.shared_held += delta;
    if cur + delta > shared.peak {
        shared.peak = cur + delta;
    }
    true
}
fn pool_budget_release(p: &mut SiftScopePoolC) {
    if !p.shared.is_null() && p.shared_held > 0 {
        let shared = unsafe { &mut *p.shared };
        shared.used -= shared.used.min(p.shared_held);
        p.shared_held = 0;
    }
}
fn pool_fit_spill(p: &mut SiftScopePoolC) {
    unsafe {
        let mut room = spill_room(p.limit);
        if p.spill.block() >= SIFT_SCOPE_SPILL_BLK && !p.shared.is_null() {
            let slim = (&*p.shared).limit;
            if slim / 24 > room {
                room = (slim / 24).min(48 * 1024);
            }
        }
        if !p.shared.is_null() {
            let shared = &*p.shared;
            let live = pool_budget_live(shared);
            if live + u64::from(p.spill.block()).min(room.max(BLCKSZ as u64)) + BLCKSZ as u64 > shared.limit {
                room = room.min(32 * 1024);
            }
        }
        p.spill.plan_block(u64::from(p.spill.block()).min(room.max(BLCKSZ as u64)) as u32);
        let rslots = sift_scpool_read_slots(p.limit, p.spill.block());
        p.spill.set_slots(p.spill.slots().min(rslots).max(1));
    }
}
fn pool_write(p: &mut SiftScopePoolC, bytes: &[u8]) -> Result<(), sift_host::SiftError> {
    sift_f2a_phase_visit_pool(1);
    p.spill.append(bytes)
}
pub fn sift_rs_f2a_scpool_init_blk(
    pr: &mut SiftScopePoolC,
    mcxt: &HostMemCtx,
    limit: u64,
    blk: u32,
    nslots: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch_to(mcxt);
        *pr = sift_pg_base::zero::FromZeros::new_zeroed();
        pr.mcxt = mcxt.as_ptr();
        pr.limit = scpool_clamp_inline_limit(limit);
        pr.spill = Spill::new(None, mcxt.as_ptr(), c"scope pool", blk, nslots);
        let data = palloc(1024, false).cast::<c_char>();
        sift_pg_base::guard::write_opt(data, 0);
        pr.bytes = StringInfoDataC { data, len: 0, maxlen: 1024, cursor: 0 };
        drop(_mcxt);
        Ok(())
    }
}
impl SiftScopePoolC {
    #[inline]
    pub(crate) fn init(&mut self, mcxt: &HostMemCtx, limit: u64) -> Result<(), sift_host::SiftError> {
        sift_scpool_init(self, mcxt, limit)
    }
}
pub(crate) fn sift_scpool_init(
    pr: &mut SiftScopePoolC,
    mcxt: &HostMemCtx,
    limit: u64,
) -> Result<(), sift_host::SiftError> {
    sift_rs_f2a_scpool_init_blk(pr, mcxt, limit, SIFT_SCOPE_POOL_BLK, SIFT_SCOPE_SPILL_SLOTS)
}
pub fn sift_rs_f2a_scpool_init_entries(
    pr: &mut SiftScopePoolC,
    parent: &HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_pool(0);
        let cap = (SIFT_SCOPE_POOL_BLK * 3 / 4) as i32;
        let data = palloc_in(parent, cap as usize, false).cast::<c_char>();
        if data.is_null() {
            return Err(crate::err_of(SiftStatus::ErrOom, "out of memory"));
        }
        *pr = sift_pg_base::zero::FromZeros::new_zeroed();
        pr.mcxt = parent.as_ptr();
        pr.limit = (cap - 1) as u64;
        pr.spill = Spill::new(None, parent.as_ptr(), c"scope slice directory", 0, 0);
        *data = 0;
        pr.bytes = StringInfoDataC { data, len: 0, maxlen: cap, cursor: 0 };
        Ok(())
    }
}
pub(crate) unsafe fn sift_scpool_attach_budget(p: &mut SiftScopePoolC, budget: *mut SiftScopePoolBudgetC) {
    unsafe {
        let pr = &mut *p;
        pool_budget_release(pr);
        pr.shared = budget;
        if !budget.is_null() && !pr.bytes.data.is_null() && pr.bytes.maxlen > 0 {
            let init = pr.bytes.maxlen as u64;
            pr.shared_held = init;
            let br = &mut *budget;
            br.used += init;
            if br.used > br.peak {
                br.peak = br.used;
            }
        }
    }
}
/// Appends `len` bytes at `off` of `src` as the compressed blocks they are, when both files have equal blocks.
fn copy_blocks(pr: &mut SiftScopePoolC, src: &mut Spill, mut off: u64, mut len: u64) -> Result<bool, SiftError> {
    sift_f2a_phase_visit_pool(2);
    let blk = u64::from(src.block());
    if !src.is_open()
        || blk == 0
        || len < blk
        || !off.is_multiple_of(blk)
        || !pr.owned_len.is_multiple_of(blk)
        || (!pr.spill.is_open() && pr.owned_len + len <= pr.limit)
    {
        return Ok(false);
    }
    if !pr.spill.is_open() {
        pr.spill.plan_block(src.block());
        let scaled = SIFT_SCOPE_SPILL_SLOTS * SIFT_SCOPE_POOL_BLK / src.block();
        pr.spill.set_slots(scaled.max(1));
        pool_fit_spill(pr);
    }
    if pr.spill.block() != src.block() {
        return Ok(false);
    }
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(pr.mcxt) };
    let mut buf = vec![0u8; blk as usize];
    while len > 0 {
        let take = len.min(blk);
        sift_pg_base::pg::check_interrupts()?;
        if pr.spill.is_open() && take == blk {
            pr.spill.append_block(src, (off / blk) as u32, &mut buf)?;
            pr.owned_len += blk;
            pr.len += blk;
        } else {
            src.read_at(off, &mut buf[..take as usize])?;
            pr.append(&buf[..take as usize])?;
        }
        off += take;
        len -= take;
    }
    Ok(true)
}
fn next_pool_ref(p: &SiftScopePoolC, off: u64) -> u32 {
    p.refs().partition_point(|r| r.off + r.len <= off) as u32
}
fn append_ref(p: &mut SiftScopePoolC, source: Section<'_>) -> Result<(), sift_host::SiftError> {
    let len = source.len();
    unsafe {
        if p.nrefs > 0 {
            let prev = &mut sift_pg_base::guard::opt_slice_mut(p.refs, p.nrefs as usize)[(p.nrefs - 1) as usize];
            if prev.off + prev.len == p.len
                && let Some(joined) = prev.source.get().join(&source)
            {
                prev.source.set(joined);
                prev.len += len;
                p.len += len;
                return Ok(());
            }
        }
        if p.nrefs == p.cap_refs {
            let cap = (p.cap_refs * 2).max(16);
            if (cap as usize) > PG_MAX_ALLOC_SIZE / size_of::<SiftScopePoolRefC>() {
                return Err(crate::err_of_hint(
                    SiftStatus::ErrLimit,
                    "scope pool reference index exceeds memory limit",
                    "Use fewer scope keys or partitions per summary build.",
                ));
            }
            p.refs = regrow_in(p.mcxt, p.refs.cast(), (cap as usize) * size_of::<SiftScopePoolRefC>())
                .cast::<SiftScopePoolRefC>();
            p.cap_refs = cap;
        }
        let slots = p.refs.cast::<core::mem::MaybeUninit<SiftScopePoolRefC>>();
        let r = sift_pg_base::guard::opt_slice_mut(slots, p.cap_refs as usize)[p.nrefs as usize]
            .write(SiftScopePoolRefC { off: p.len, len, owned_off: p.owned_len, source: SiftScopeSectionC::default() });
        r.source.set(source);
        p.nrefs += 1;
        p.len += len;
        Ok(())
    }
}
impl ScopeOut for SiftScopePoolC {
    fn append(&mut self, data: &[u8]) -> Result<(), SiftError> {
        let len = data.len() as u64;
        unsafe {
            if len == 0 {
                return Ok(());
            }

            if !self.spill.is_open() {
                let eff_limit = scpool_clamp_inline_limit(self.limit);
                let over_own = len > eff_limit || self.owned_len > eff_limit - len;
                let mut want_cap = if over_own { 0 } else { pool_next_cap(&self.bytes, len) };
                let mut over_shared = !over_own && !pool_budget_charge(self, want_cap);
                let tfl = sift_f2a_temp_file_limit();
                if over_shared && tfl == 0 && !self.shared.is_null() {
                    let (shared, need) = (&*self.shared, (self.bytes.len as u64) + len + 1);
                    let cur = pool_budget_live(shared);
                    let max_cap = if cur < shared.limit {
                        (PG_MAX_ALLOC_SIZE as u64).min(self.shared_held + (shared.limit - cur))
                    } else {
                        self.shared_held
                    };
                    if need <= max_cap {
                        let step = (self.bytes.maxlen as u64).max(BLCKSZ as u64) / 4;
                        let grow = need.max((self.bytes.maxlen as u64) + step.max(BLCKSZ as u64));
                        want_cap = max_cap.min(grow);
                        if pool_budget_charge(self, want_cap) {
                            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(self.mcxt);
                            self.bytes.data = crate::cube::common::regrow_in(
                                core::ptr::null_mut(),
                                self.bytes.data.cast(),
                                want_cap as usize,
                            )
                            .cast::<c_char>();
                            self.bytes.maxlen = want_cap as i32;
                            drop(_mcxt);
                            over_shared = false;
                        }
                    }
                }
                if over_own || over_shared {
                    if tfl == 0 {
                        let (need, lim) = if over_shared {
                            let shared = &*self.shared;
                            let cur = pool_budget_live(shared);
                            (cur + want_cap.saturating_sub(self.shared_held), shared.limit)
                        } else {
                            (self.owned_len + len, eff_limit)
                        };
                        let name = self.spill.name();
                        let msg = format!(
                            "scope build pool \"{name}\" needs {need} bytes, more than its {lim}-byte memory budget with temp_file_limit = 0"
                        );
                        return Err(crate::err_of_hint(
                            SiftStatus::ErrLimit,
                            &msg,
                            "Raise maintenance_work_mem or temp_file_limit.",
                        ));
                    }
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(self.mcxt);
                    self.spill.create_file()?;
                    #[cfg(feature = "testing")]
                    if self.spill.block() == 0 {
                        crate::cube::fanout::transition(self);
                    }
                    let keep_prefix = self.spill.block() != 0 && {
                        pool_fit_spill(self);
                        !over_shared
                            && (self.shared.is_null() || {
                                let shared = &*self.shared;
                                let live = pool_budget_live(shared);
                                live + u64::from(self.spill.block()) + BLCKSZ as u64 <= shared.limit
                            })
                    };
                    let inline = core::mem::take(&mut self.bytes);
                    let bytes = inline.data.cast::<u8>();
                    let res_w = if keep_prefix {
                        self.spill.adopt(bytes, inline.len as u64, eff_limit.min(inline.maxlen as u64), true)
                    } else {
                        let copied = pool_write(self, sift_pg_base::guard::opt_slice(bytes, inline.len as usize));
                        pfree(bytes);
                        copied
                    };
                    if !self.spill.has_prefix() {
                        pool_budget_release(self);
                    }
                    drop(_mcxt);
                    res_w?;
                }
            }
            if self.spill.is_open() {
                pool_write(self, data)?;
            } else {
                PgBytes::from_mut((&raw mut self.bytes).cast()).append(data)?;
                if !self.shared.is_null() && (self.bytes.maxlen as u64) < self.shared_held {
                    let refund = self.shared_held - (self.bytes.maxlen as u64);
                    let shared = &mut *self.shared;
                    shared.used -= shared.used.min(refund);
                    self.shared_held -= refund;
                }
            }
            self.len += len;
            self.owned_len += len;
            Ok(())
        }
    }
    fn len(&self) -> u64 {
        self.len
    }
    fn borrow_source(&self) -> *const c_void {
        self.borrow_source
    }
    fn borrow(&mut self, s: Section<'_>, mut off: u64, mut len: u64) -> Result<bool, SiftError> {
        unsafe {
            if s.memory().is_some() || len == 0 {
                return Ok(false);
            }
            if let Some(from) = s.reader::<CSiftHandoffReader>().map(core::cell::UnsafeCell::get) {
                s.range(off, len)?;
                // SAFETY: nothing else uses the reader of a section while the section is read.
                return copy_blocks(self, { &mut (*from).lz4 }, s.reader_off() + off, len);
            }
            if self.borrow_source.is_null() {
                return Ok(false);
            }
            if s.reader::<CScopeChunkReader>()
                .map(core::cell::UnsafeCell::get)
                .is_some_and(|r| ptr::eq(r.cast(), self.borrow_source))
            {
                append_ref(self, s.range(off, len)?)?;
                return Ok(true);
            }
            let Some(from) = s.reader::<SiftScopePoolC>().map(core::cell::UnsafeCell::get) else {
                return Ok(false);
            };
            // SAFETY: nothing else uses the reader of a section while the section is read.
            let from = { &*from };
            if from.borrow_source != self.borrow_source || from.nrefs == 0 {
                return Ok(false);
            }
            s.range(off, len)?;
            off += s.reader_off();
            // SAFETY: `refs` holds `nrefs` references.
            let refs = from.refs();
            let mut i = next_pool_ref(from, off) as usize;
            while len > 0 {
                let next = refs.get(i);
                let take = match next {
                    Some(r) if off >= r.off => {
                        let take = len.min(r.off + r.len - off);
                        append_ref(self, r.source.get().range(off - r.off, take)?)?;
                        i += 1;
                        take
                    }
                    _ => {
                        let take = next.map_or(len, |r| len.min(r.off - off));
                        sift_rs_f2a_scpool_append_section(self, from.section(), off, take)?;
                        take
                    }
                };
                off += take;
                len -= take;
            }
            Ok(true)
        }
    }
}
/// Takes `len` bytes of `section` by reference when the pool can, else as a copy.
pub(crate) fn pool_take(pool: &mut dyn ScopeOut, section: Section<'_>, off: u64, len: u64) -> Result<(), SiftError> {
    if pool.borrow(section, off, len)? {
        return Ok(());
    }
    sift_rs_f2a_scpool_append_section(pool, section, off, len)
}
