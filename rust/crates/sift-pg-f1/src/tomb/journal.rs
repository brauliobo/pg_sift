use crate::store::shims::{
    sift_f1lt_jdir_read_page_try, sift_f1lt_journal_test_note, sift_f1lt_read_tomb_page_try,
    sift_f1lt_visit_journal_phase,
};
use crate::tomb::runtime::{CSiftTombLog, CSiftTombPageRead, tomb_corrupt};
use crate::tomb::tomb::{CSiftTomb, as_tomb_slice};
use core::cell::Cell;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_maint::pjdir::PjdirError;
use sift_maint::tomb::{
    PairJournalSummary, SIFT_TOMB_CAP, build_journal_summary, chain_step_is_cycle, should_skip_journal_page,
};
use sift_pg_base::pg::{McxtOps, McxtRef, PgBox};
const JPAGES_SLOTS: usize = 512;
#[derive(Copy, Clone, Debug)]
struct JournalSummarySlot {
    generation: u64,
    sum: PairJournalSummary,
}
#[derive(Copy, Clone, Debug)]
struct JournalPosition {
    generation: u64,
    synced_published: u64,
    dir_blk: u32,
    dir_pos: u16,
}
#[derive(Debug)]
pub(super) struct JournalPages {
    directory: Cell<JournalPosition>,
    page: [Cell<JournalSummarySlot>; JPAGES_SLOTS],
}
sift_pg_base::from_zeros!(JournalPages, CSiftTombPageRead);
impl JournalPages {
    pub(super) fn store(&self, generation: u64, sum: PairJournalSummary) {
        self.page[(sum.block as usize) % JPAGES_SLOTS].set(JournalSummarySlot { generation, sum });
    }
}
pub(crate) struct JournalWalk<'a> {
    rel: &'a HostRel,
    pages: &'a JournalPages,
    generation: u64,
    remaining: u64,
    tags: Option<[u64; 4]>,
    xmin: u32,
    block: u32,
    dir_blk: u32,
    dir_pos: u16,
    ordinal: u32,
    pos: u32,
    read: PgBox<'a, CSiftTombPageRead>,
}
pub(crate) fn jdir_err(rel: &HostRel, blk: u32, e: PjdirError) -> sift_host::SiftError {
    let what = match e {
        PjdirError::Damaged => "is damaged",
        PjdirError::BadChecksum => "has a bad checksum",
    };
    tomb_corrupt(rel, &format!("Pair journal directory page {blk} {what}."))
}
impl CSiftTombLog {
    pub(super) fn journal_pages(&mut self) -> Result<&JournalPages, sift_host::SiftError> {
        let pages = match self.journal_pages {
            Some(pages) => pages,
            None => {
                // SAFETY: the cache lives in its log's context.
                let cx = unsafe { McxtRef::from_raw(self.context()?.as_ptr()) };
                let mut pages = cx.zeroed::<JournalPages>()?;
                pages.directory.get_mut().dir_blk = INVALID_BLOCK_NUMBER;
                *self.journal_pages.insert(pages.leak().into())
            }
        };
        // SAFETY: the cache lives with the log and slots have interior mutability.
        Ok(unsafe { pages.as_ref() })
    }
}
impl<'a> JournalWalk<'a> {
    pub(crate) fn begin(
        rel: &'a HostRel,
        t: &'a mut CSiftTombLog,
        xmin: u32,
        tags: Option<&[u64; 4]>,
        cx: McxtRef<'a>,
    ) -> Result<Self, sift_host::SiftError> {
        sift_f1lt_visit_journal_phase(0);
        let read = cx.zeroed()?;
        sift_f1lt_visit_journal_phase(1);
        let (generation, dir_head, dir_tail, published, block) =
            (t.generation, t.dir_head, t.dir_tail, t.published, t.head);
        let pages = t.journal_pages()?;
        let mut pg = pages.directory.get();
        sift_f1lt_visit_journal_phase(2);
        if pg.generation != generation {
            pg.generation = generation;
            pg.dir_blk = dir_head;
            pg.dir_pos = 0;
            pg.synced_published = 0;
        } else if pg.dir_blk == INVALID_BLOCK_NUMBER && dir_head != INVALID_BLOCK_NUMBER {
            pg.dir_blk = dir_head;
            pg.dir_pos = 0;
        }
        if pg.dir_blk != INVALID_BLOCK_NUMBER && !(pg.dir_blk == dir_tail && pg.synced_published == published) {
            let (mut blk, mut vis) = (pg.dir_blk, 0u32);
            let mut tmp_ents = [PairJournalSummary::default(); 150];
            while blk != INVALID_BLOCK_NUMBER {
                crate::store::host::try_check_interrupts()?;
                vis = vis.saturating_add(1);
                if vis > 4096 {
                    let nblks = crate::store::host::try_rel_nblocks(rel)?;
                    if chain_step_is_cycle(vis, nblks, 4096) {
                        return Err(tomb_corrupt(rel, "The pair journal directory chain forms a loop."));
                    }
                }
                let snap = sift_f1lt_jdir_read_page_try(rel, generation, blk, pg.dir_pos, &mut tmp_ents)?;
                let count = snap.nrecs.saturating_sub(pg.dir_pos) as usize;
                for item in tmp_ents.iter().take(count) {
                    pages.store(generation, *item);
                }
                if snap.next != INVALID_BLOCK_NUMBER {
                    blk = snap.next;
                    pg.dir_blk = snap.next;
                    pg.dir_pos = 0;
                } else {
                    pg.dir_blk = blk;
                    pg.dir_pos = snap.nrecs;
                    break;
                }
            }
            pg.synced_published = published;
        }
        pages.directory.set(pg);
        Ok(Self {
            rel,
            pages,
            generation,
            remaining: published,
            tags: tags.copied(),
            xmin,
            block,
            dir_blk: dir_head,
            dir_pos: 0,
            ordinal: 0,
            pos: 0,
            read,
        })
    }
    pub(crate) fn next_entry(&mut self) -> Result<Option<CSiftTomb>, sift_host::SiftError> {
        sift_f1lt_visit_journal_phase(3);
        let rel = self.rel;
        while self.pos == self.read.nent {
            if self.remaining == 0 {
                return Ok(None);
            }
            crate::store::host::try_check_interrupts()?;
            self.ordinal = self.ordinal.saturating_add(1);
            let bad_ord = if self.block == INVALID_BLOCK_NUMBER {
                true
            } else if self.ordinal > 4096 {
                let nblks = crate::store::host::try_rel_nblocks(rel)?;
                chain_step_is_cycle(self.ordinal, nblks, 4096)
            } else {
                false
            };
            if bad_ord {
                return Err(tomb_corrupt(rel, "The journal chain does not match its header."));
            }
            let slot = self.pages.page[(self.block as usize) % JPAGES_SLOTS].get();
            let mut have = slot.generation == self.generation && slot.sum.block == self.block;
            let mut sum = slot.sum;
            if !have && self.dir_blk != INVALID_BLOCK_NUMBER {
                let mut single = PairJournalSummary::default();
                let snap = sift_f1lt_jdir_read_page_try(
                    rel,
                    self.generation,
                    self.dir_blk,
                    self.dir_pos,
                    core::slice::from_mut(&mut single),
                )?;
                if self.dir_pos >= snap.nrecs {
                    self.dir_blk = snap.next;
                    self.dir_pos = 0;
                    have = false;
                } else {
                    sum = single;
                    self.dir_pos += 1;
                    self.pages.store(self.generation, sum);
                    if self.dir_pos >= snap.nrecs {
                        self.dir_blk = snap.next;
                        self.dir_pos = 0;
                    }
                    have = sum.block == self.block;
                }
            }
            if have
                && sum.nent > 0
                && sum.next != INVALID_BLOCK_NUMBER
                && u64::from(sum.nent) <= self.remaining
                && should_skip_journal_page(self.xmin, self.tags.is_some(), self.tags.as_ref(), &sum)
            {
                self.remaining -= u64::from(sum.nent);
                self.block = sum.next;
                sift_f1lt_journal_test_note(0, 0, 1);
                continue;
            }
            unsafe {
                sift_f1lt_read_tomb_page_try(
                    rel,
                    self.generation,
                    self.block,
                    0,
                    false,
                    self.remaining,
                    &mut self.read,
                )?
            };
            let read_n = (self.read.nent as usize).min(SIFT_TOMB_CAP);
            let rs_sum = build_journal_summary(self.block, self.read.next, as_tomb_slice(&self.read.entries[..read_n]));
            self.pages.store(self.generation, rs_sum);
            self.read.nent = self.remaining.min(u64::from(self.read.nent)) as u32;
            self.remaining -= u64::from(self.read.nent);
            self.block = self.read.next;
            self.pos = 0;
            sift_f1lt_journal_test_note(1, u64::from(self.read.nent), 0);
        }
        let idx = self.pos as usize;
        self.pos += 1;
        Ok(Some(self.read.entries[idx]))
    }
}
