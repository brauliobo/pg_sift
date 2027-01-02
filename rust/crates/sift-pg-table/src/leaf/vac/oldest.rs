//! Oldest transaction id that a Format 2 table still needs: the most that `relfrozenxid` may become.

use super::source::{EntryParts, PinnedPart};
use super::{VacuumTable, cutoff};
use crate::cd::fold::sift_rs_col_delta_oldest;
use crate::common::{SIFT_GDESC_ALL_FROZEN, SIFT_PAGE_HDR_SIZE};
use crate::host::{
    sift_f2_pg_blk_read_try, sift_f2_pg_buf_unlock_release, sift_f2_pg_page_expect_try, sift_f2d_read_next_fxid,
    sift_l0_dir_pages, sift_l0_slab_is_dir,
};
use crate::leaf::cd_disk::cd_corrupt_err;
use crate::leaf::lock::xid_fxid_at;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::format::SIFT_PART_FLAG_UNFROZEN;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};
use sift_abi::xid::{fxid_is_normal, xid_is_normal};
use sift_f2_l0::l0_wire::L0SlabPageHeader;
use sift_f2_l0::oldest::{pend_del_page_oldest, slab_page_oldest};
use sift_f2_l0::pend_del::PendDelPageHeader;
use sift_f2_l0::{DvHeader, SIFT_DV_FLAG_HAS_XMAX, SIFT_DV_MAGIC};
use sift_f2_manifest::wire::{SiftPartDesc, SiftPartitionEntry};
use sift_pg_base::abi::consts::BUFFER_LOCK_SHARE;
use sift_pg_base::abi::consts_shared::{SIFT_PART_ID_ANY, SIFT_PT_L0_SLAB, SIFT_PT_PEND_DEL};
use sift_pg_base::pg::vacuum::VacuumRel;
use sift_pg_base::pg::{PgError, check_interrupts, guard};

const SIFT_PT_DELVEC: u16 = 36;
const CHAIN_WALK_MAX: u32 = 10_000_000;

/// `certain` is false when a page or a part does not tell which transaction it still needs.
#[derive(Debug)]
pub struct Oldest<'a> {
    table: VacuumTable<'a>,
    next: u64,
    pub xid: u64,
    pub certain: bool,
}

impl<'a> Oldest<'a> {
    pub fn below(table: VacuumTable<'a>, limit: u64) -> Self {
        Self { table, next: sift_f2d_read_next_fxid(), xid: limit, certain: true }
    }

    fn note(&mut self, found: Option<u64>) {
        match found {
            Some(xid) if fxid_is_normal(xid) => self.xid = self.xid.min(xid),
            Some(_) => {}
            None => self.certain = false,
        }
    }

    fn full(&self) -> impl Fn(u32) -> u64 + Copy + use<> {
        let next = self.next;
        move |xid| xid_fxid_at(next, xid)
    }

    fn read_page<T>(
        &self,
        block: u32,
        (page_type, generation, part_id): (u16, u64, u32),
        read: impl FnOnce(&[u8; BLCKSZ]) -> T,
    ) -> Result<T, PgError> {
        let (mut buffer, mut page) = (0i32, ptr::null_mut());
        // SAFETY: the page stays pinned and locked until it is read.
        unsafe {
            guard(|| {
                sift_f2_pg_blk_read_try(
                    self.table.rel.handle(),
                    block,
                    BUFFER_LOCK_SHARE,
                    &raw mut buffer,
                    &raw mut page,
                )?;
                sift_f2_pg_page_expect_try(self.table.rel.handle(), page, block, page_type, generation, part_id)
            })??;
            let found = read(&*page.cast());
            guard(|| sift_f2_pg_buf_unlock_release(buffer))?;
            Ok(found)
        }
    }

    pub fn chain(&mut self, part_id: u64, mut block: u32, page_type: u16) -> Result<(), PgError> {
        let full = self.full();
        for _ in 0..CHAIN_WALK_MAX {
            check_interrupts()?;
            if block == INVALID_BLOCK_NUMBER {
                return Ok(());
            }
            let (found, link) = self.read_page(block, (page_type, 0, part_id as u32), |page| {
                let data = &page[SIFT_PAGE_HDR_SIZE..];
                if page_type == SIFT_PT_L0_SLAB {
                    (slab_page_oldest(page, full), Ok(L0SlabPageHeader::of(page).link_blk))
                } else {
                    (pend_del_page_oldest(page, full), PendDelPageHeader::decode(data).map(|header| header.link_blk))
                }
            })?;
            self.note(found);
            block = link?;
        }
        self.note(None);
        Ok(())
    }

    pub fn slab(&mut self, part_id: u64, head: u32) -> Result<(), PgError> {
        let rel = self.table.rel.as_raw();
        // SAFETY: the table is open; the callback gets this value back.
        unsafe {
            if head == INVALID_BLOCK_NUMBER
                || !guard(|| sift_l0_slab_is_dir(sift_pg_base::pg::held(rel), part_id, head))?
            {
                return self.chain(part_id, head, SIFT_PT_L0_SLAB);
            }
            guard(|| sift_l0_dir_pages(rel, part_id, head, note_slab_page, ptr::from_mut(self).cast()))?;
        }
        Ok(())
    }

    pub fn partition(&mut self, entry: &SiftPartitionEntry) -> Result<(), PgError> {
        let tail = self.table.tail(entry)?;
        self.slab(entry.part_id, tail.l0_head)?;
        self.chain(entry.part_id, tail.pd_head, SIFT_PT_PEND_DEL)?;
        if tail.has_col_delta {
            let rel = self.table.rel.as_raw();
            // SAFETY: the table is open, and the entry outlives the call.
            self.note(guard(|| unsafe { sift_rs_col_delta_oldest(&*rel, &*ptr::from_ref(entry).cast()) })??);
        }
        let mut parts = EntryParts::open(self.table, *entry)?;
        while let Some(page) = parts.next()? {
            page.iter().try_for_each(|part| self.part(entry.part_id, part))?;
        }
        parts.close()
    }

    fn part(&mut self, part_id: u64, part: &SiftPartDesc) -> Result<(), PgError> {
        let mut rows = u32::from(part.flags) & SIFT_PART_FLAG_UNFROZEN != 0;
        if rows && fxid_is_normal(part.min_xid) {
            self.note(Some(part.min_xid));
            rows = false;
        }
        let marks = part.dv_blk != INVALID_BLOCK_NUMBER && self.marks_hide_oldest(part)?;
        if rows || marks {
            self.pinned_part(part_id, part, rows, marks)?;
        }
        Ok(())
    }

    fn marks_hide_oldest(&mut self, part: &SiftPartDesc) -> Result<bool, PgError> {
        let header = self.read_page(part.dv_blk, (SIFT_PT_DELVEC, part.dv_gen, SIFT_PART_ID_ANY), |page| {
            DvHeader::decode(&page[SIFT_PAGE_HDR_SIZE..])
        })??;
        if header.magic != SIFT_DV_MAGIC {
            self.note(None);
            return Ok(false);
        }
        if header.flags & SIFT_DV_FLAG_HAS_XMAX == 0 {
            return Ok(false);
        }
        self.note(Some(header.xid_min));
        Ok(!fxid_is_normal(header.xid_min))
    }

    fn pinned_part(&mut self, part_id: u64, part: &SiftPartDesc, rows: bool, marks: bool) -> Result<(), PgError> {
        let (pin, full) = (PinnedPart::open(self.table, part_id, part)?, self.full());
        for at in 0..pin.granules() {
            check_interrupts()?;
            let granule = pin.granule(at);
            if rows && granule.flags & SIFT_GDESC_ALL_FROZEN == 0 {
                self.note(Some(granule.min_xid).filter(|&xid| fxid_is_normal(xid)));
            }
            if marks {
                let deleters = pin.marks(at)?.map_or(&[][..], |marks| marks.1);
                deleters.iter().filter(|by| xid_is_normal(by.xmax)).for_each(|by| self.note(Some(full(by.xmax))));
            }
        }
        pin.release()
    }
}

unsafe extern "C" fn note_slab_page(oldest: *mut c_void, _: u32, page: *const c_char) {
    // SAFETY: `slab` passes itself, and the page is whole.
    let (oldest, page) = unsafe { (&mut *oldest.cast::<Oldest<'_>>(), &*page.cast::<[u8; BLCKSZ]>()) };
    oldest.note(slab_page_oldest(page, oldest.full()));
}

/// `relfrozenxid` of a table as a full transaction id, or 0 for a relation that has none.
pub fn frozen_xid(rel: VacuumRel<'_>) -> u64 {
    let xid = rel.stats().frozen_xid;
    if xid_is_normal(xid) { cutoff(sift_f2d_read_next_fxid(), xid) } else { 0 }
}

/// Reports a partition that still needs a transaction older than the `relfrozenxid` of its table.
pub fn check_partition_oldest(rel: VacuumRel<'_>, entry: &SiftPartitionEntry) -> Result<(), PgError> {
    let (part_id, frozen) = (entry.part_id, frozen_xid(rel));
    if frozen == 0 {
        return Ok(());
    }
    let table = VacuumTable::open(rel)?;
    let Some(entry) = table.entry(entry)? else { return Ok(()) };
    let mut oldest = Oldest::below(table, u64::MAX);
    oldest.partition(&entry)?;
    let damage = if !oldest.certain {
        format!("Partition {part_id} does not tell its oldest transaction id.")
    } else if oldest.xid < frozen {
        format!(
            "Partition {part_id} needs transaction {}, and relfrozenxid of the table is {}. VACUUM (FREEZE) repairs it.",
            oldest.xid as u32, frozen as u32
        )
    } else {
        return Ok(());
    };
    Err(cd_corrupt_err(rel.handle(), &damage).into())
}
