use crate::f2::cube::abi::{
    SIFT_GRANULE_ROWS, SiftMemberRunC, SiftMembershipC, SiftMembershipsC, sift_f2a_mcxt_mem_allocated,
    sift_f2a_phase_visit_member,
};
use crate::f2::cube::{palloc_in, pfree};
use core::mem::size_of;
use core::ptr;
use sift_abi::bytes::Record;
use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;
use sift_pg_base::pg::{SpillFile, SpillPos};
const MEMBER_KEY_BYTES: usize = size_of::<u64>();
const MEMBER_PAGE: u64 = (BLCKSZ / MEMBER_KEY_BYTES) as u64;
const MERGE_BYTES: usize = 512 * MEMBER_KEY_BYTES;
/// What an open file holds in memory, which is its buffer.
const MEMBER_FILE_BYTES: usize = BLCKSZ;
const MEMBER_RUN: u32 = SIFT_GRANULE_ROWS as u32;
const MEMBER_RUN_MAX: u32 = sift_f2_cube::pcontrib_order::MEMBER_RUN_MAX;
const MEMBER_INCLUDED: u32 = 1u32 << 31;
#[inline]
const fn membership_key(item: SiftMembershipC) -> u64 {
    let ord = ((item.hi as u32) << 16) | (item.lo as u32);
    let inc = if (item.run & (1u16 << 15)) != 0 { MEMBER_INCLUDED } else { 0 };
    let run_idx = (item.run as u32) & ((1u32 << 15) - 1);
    ((ord as u64) << 32) | ((inc | run_idx) as u64)
}
unsafe fn member_write(m: &mut SiftMembershipsC) -> Result<(), SiftError> {
    unsafe {
        sift_f2a_phase_visit_member(0);
        if !m.sorted && m.n > 1 {
            let s = sift_pg_base::guard::opt_slice_mut(m.items, m.n as usize);
            sift_host::sort::sort_unstable_by_key(&mut s[..], |&x| membership_key(x));
        }
        let mut buf = Vec::with_capacity(m.n as usize * 8);
        let items_s = sift_pg_base::guard::opt_slice(m.items, m.n as usize);
        for i in 0..(m.n as usize) {
            let val = membership_key(items_s[i]);
            buf.extend_from_slice(&val.to_ne_bytes());
        }
        if m.file.is_none() {
            m.file = Some(SpillFile::for_query()?);
        }
        if let Some(file) = &m.file {
            file.write(&buf)?;
        }
        m.n = 0;
        m.sorted = true;
        m.last_key = 0;
        Ok(())
    }
}
pub unsafe fn sift_sbld_run_uid(mr: &mut SiftMembershipsC, member: i64) -> u32 {
    unsafe {
        if mr.no_uid || mr.nuniq > 64 {
            return u32::from(u16::MAX);
        }
        if mr.mtab.is_null() {
            mr.mtab = palloc_in(sift_pg_base::pg::context(mr.cx), 64 * size_of::<i64>(), false).cast();
        }
        let tab = mr.mtab.cast::<i64>();
        let tab_s = sift_pg_base::guard::opt_slice(tab, mr.nuniq as usize);
        for i in 0..(mr.nuniq as usize) {
            if tab_s[i] == member {
                return i as u32;
            }
        }
        if mr.nuniq == 64 {
            mr.nuniq = 65;
            return u32::from(u16::MAX);
        }
        let uid = mr.nuniq;
        tab.add(uid as usize).write(member);
        mr.nuniq += 1;
        uid
    }
}
pub unsafe fn sift_sbld_run_put(mr: &mut SiftMembershipsC, start: u32, len: u32, uid: u32, excluded: bool) -> u32 {
    let idx = mr.nruns;
    unsafe {
        crate::f2::cube::pg_vec_push_in(
            sift_pg_base::pg::context(mr.cx),
            &mut mr.runs,
            &mut mr.nruns,
            &mut mr.capruns,
            64,
            SiftMemberRunC { start: start as u16, len: len as u16, excl: u16::from(excluded), uid: uid as u16 },
        );
    }
    idx
}
pub unsafe fn sift_rs_f2a_sbld_member_put(
    mr: &mut SiftMembershipsC,
    ord: u32,
    run_idx: u32,
    excluded: bool,
) -> Result<(), SiftError> {
    unsafe {
        sift_f2a_phase_visit_member(1);
        let tagged = run_idx | if excluded { 0 } else { MEMBER_INCLUDED };
        let key = (u64::from(ord) << 32) | u64::from(tagged);
        if mr.total == 0 {
            mr.items = palloc_in(
                sift_pg_base::pg::context(mr.cx),
                (MEMBER_RUN as usize) * size_of::<SiftMembershipC>(),
                false,
            )
            .cast::<SiftMembershipC>();
            mr.cap = MEMBER_RUN;
            mr.sorted = true;
            mr.last_key = 0;
        } else if mr.n == mr.cap {
            let max_cap = if mr.pad0 >= MEMBER_RUN {
                mr.pad0.min(MEMBER_RUN_MAX)
            } else if mr.no_uid {
                MEMBER_RUN
            } else {
                MEMBER_RUN_MAX
            };
            if mr.file.is_none() && mr.cap < max_cap {
                let new_cap = (mr.cap.saturating_mul(2)).min(max_cap);
                let new_items = palloc_in(
                    sift_pg_base::pg::context(mr.cx),
                    (new_cap as usize) * size_of::<SiftMembershipC>(),
                    false,
                )
                .cast::<SiftMembershipC>();
                sift_pg_base::guard::copy_opt(mr.items, new_items, mr.n as usize);
                pfree(mr.items);
                mr.items = new_items;
                mr.cap = new_cap;
            } else {
                member_write(mr)?;
            }
        }
        if mr.n > 0 && key < mr.last_key {
            mr.sorted = false;
        }
        mr.last_key = key;
        let idx = mr.n as usize;
        mr.items.add(idx).write(SiftMembershipC {
            hi: (ord >> 16) as u16,
            lo: ord as u16,
            run: (run_idx as u16) | if excluded { 0 } else { 1u16 << 15 },
        });
        mr.n += 1;
        mr.total += 1;
        mr.row_total += if !mr.runs.is_null() {
            u64::from(sift_pg_base::guard::opt_slice(mr.runs, mr.nruns as usize)[run_idx as usize].len)
        } else {
            1
        };
        Ok(())
    }
}
/// Reads one sorted run of a file of keys.
struct MemberCursor<'a> {
    file: &'a SpillFile,
    pos: u64,
    end: u64,
    page: [u8; BLCKSZ],
}
impl<'a> MemberCursor<'a> {
    const fn new(file: &'a SpillFile, pos: u64, end: u64) -> Self {
        Self { file, pos, end, page: [0; BLCKSZ] }
    }
    /// The key at the position, `u64::MAX` after the last one.
    fn head(&mut self) -> Result<u64, SiftError> {
        sift_f2a_phase_visit_member(2);
        if self.pos == self.end {
            return Ok(u64::MAX);
        }
        if self.pos.is_multiple_of(MEMBER_PAGE) {
            sift_pg_base::pg::error::check_interrupts()?;
            let sought = self.file.seek(SpillPos::after(self.pos * MEMBER_KEY_BYTES as u64));
            sought.map_err(|_| SiftError::invariant("scope membership run: seek failed"))?;
            let keys = MEMBER_PAGE.min(self.end - self.pos) as usize;
            self.file.read(&mut self.page[..keys * MEMBER_KEY_BYTES])?;
        }
        Ok(u64::get(&self.page[(self.pos % MEMBER_PAGE) as usize * MEMBER_KEY_BYTES..][..MEMBER_KEY_BYTES]))
    }
    fn next(&mut self) -> Result<u64, SiftError> {
        self.pos += 1;
        self.head()
    }
}
/// Appends to `out` the `width` keys of `file` at `first` merged with the `width` after them.
fn member_merge(file: &SpillFile, total: u64, out: &SpillFile, first: u64, width: u64) -> Result<(), SiftError> {
    let mid = (first + width).min(total);
    let mut left = MemberCursor::new(file, first, mid);
    let mut right = MemberCursor::new(file, mid, (mid + width).min(total));
    let (mut a, mut b) = (left.head()?, right.head()?);
    sift_f2a_phase_visit_member(3);
    let mut merged = Vec::with_capacity(MERGE_BYTES);
    while a != u64::MAX || b != u64::MAX {
        merged.extend_from_slice(&a.min(b).to_ne_bytes());
        if merged.len() == MERGE_BYTES {
            out.write(&merged)?;
            merged.clear();
        }
        if a <= b {
            a = left.next()?;
        } else {
            b = right.next()?;
        }
    }
    out.write(&merged)
}
pub unsafe fn sift_rs_f2a_sbld_member_next(mr: &mut SiftMembershipsC) -> Result<(), SiftError> {
    sift_f2a_phase_visit_member(5);
    if mr.pos == mr.total {
        mr.head = u64::MAX;
        return Ok(());
    }
    mr.head = match &mr.file {
        Some(file) => file.read_one()?,
        // SAFETY: without a file all `total` items are in memory.
        None => membership_key(unsafe { sift_pg_base::guard::opt_slice(mr.items, mr.total as usize) }[mr.pos as usize]),
    };
    mr.pos += 1;
    Ok(())
}
/// Merges the sorted runs in `file` until one is left, and goes to its start.
unsafe fn merge_runs(mr: &mut SiftMembershipsC, mut file: SpillFile) -> Result<SpillFile, SiftError> {
    for width in core::iter::successors(Some(u64::from(mr.cap.max(MEMBER_RUN))), |w| w.checked_mul(2))
        .take_while(|&w| w < mr.total)
    {
        let out = SpillFile::for_query()?;
        // SAFETY: the context of the set is alive.
        let held = unsafe { sift_f2a_mcxt_mem_allocated(sift_pg_base::pg::context(mr.cx), false) };
        mr.peak = mr.peak.max(held + 2 * MEMBER_FILE_BYTES + size_of::<[MemberCursor<'_>; 2]>());
        for first in (0..mr.total).step_by((2 * width) as usize) {
            member_merge(&file, mr.total, &out, first, width)?;
        }
        file = out;
    }
    file.rewind().map_err(|_| SiftError::invariant("scope membership run: rewind failed"))?;
    Ok(file)
}
pub unsafe fn sift_rs_f2a_sbld_member_sort(mr: &mut SiftMembershipsC) -> Result<(), SiftError> {
    unsafe {
        sift_f2a_phase_visit_member(4);
        if mr.file.is_none() {
            if !mr.sorted && mr.total > 1 {
                let s = sift_pg_base::guard::opt_slice_mut(mr.items, mr.total as usize);
                sift_host::sort::sort_unstable_by_key(&mut s[..], |&x| membership_key(x));
            }
        } else {
            member_write(mr)?;
            mr.peak = sift_f2a_mcxt_mem_allocated(sift_pg_base::pg::context(mr.cx), false) + MEMBER_FILE_BYTES;
            pfree(mr.items);
            mr.items = ptr::null_mut();
        }
        if let Some(file) = mr.file.take() {
            mr.file = Some(merge_runs(mr, file)?);
        }
        sift_rs_f2a_sbld_member_next(mr)
    }
}
