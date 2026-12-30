//! Oldest transaction id that a Format 2 table still needs: the most that `relfrozenxid` may become.

use super::{SIFT_PT_DELVEC, d2_op, hold_pin_try};
use crate::cd::fold::sift_rs_col_delta_oldest;
use crate::common::{INVALID_BLOCK_NUMBER, SIFT_GDESC_ALL_FROZEN, SIFT_PAGE_HDR_SIZE};
use crate::f2::api_slot_vac::sift_vac_cutoff_fx;
use crate::host::{
    part_tail_read_inner, sift_f2_pg_blk_read_try, sift_f2_pg_buf_unlock_release, sift_f2_pg_page_expect_try,
    sift_f2_pin_unhold, sift_f2d_read_next_fxid, sift_l0_dir_pages, sift_l0_slab_is_dir, sift_r3_pin_dv_granule,
    sift_r3_pin_open, sift_source_begin, sift_source_close, sift_source_next, store_open_impl,
};
use crate::leaf::CSiftF2PgIo;
use crate::leaf::cd_disk::cd_corrupt_err;
use crate::leaf::lock::xid_fxid_at;
use crate::types::{CSiftF2PartPin, CSiftPartTailView, CSiftPartitionEntry, CSiftSourceCursor, CSiftSourcePage};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_PART_FLAG_UNFROZEN;
use sift_abi::xid::{fxid_is_normal, xid_is_normal};
use sift_f2_l0::l0_wire::L0SlabPageHeader;
use sift_f2_l0::oldest::{pend_del_page_oldest, slab_page_oldest};
use sift_f2_l0::pend_del::PendDelPageHeader;
use sift_f2_l0::{DvHeader, SIFT_DV_FLAG_ALL_SETTLED, SIFT_DV_MAGIC};
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_f2_wire::page::BLCKSZ;
use sift_host::SiftError;
use sift_pg_base::abi::consts::BUFFER_LOCK_SHARE;
use sift_pg_base::abi::consts_shared::{SIFT_PART_ID_ANY, SIFT_PT_L0_SLAB, SIFT_PT_PEND_DEL};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::result_out;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::common::CFullTransactionId;

const CHAIN_WALK_MAX: u32 = 10_000_000;

/// `certain` is false when a page or a part does not tell which transaction it still needs.
#[derive(Debug)]
pub struct Oldest {
    rel: *mut HostRel,
    pub xid: u64,
    pub certain: bool,
}

impl Oldest {
    pub fn below(rel: *mut HostRel, limit: u64) -> Self {
        Self { rel, xid: limit, certain: true }
    }

    fn note(&mut self, found: Option<u64>) {
        match found {
            Some(xid) if fxid_is_normal(xid) => self.xid = self.xid.min(xid),
            Some(_) => {}
            None => self.certain = false,
        }
    }

    fn read_page<T>(
        &self,
        blk: u32,
        expect: (u16, u64, u32),
        read: impl FnOnce(&[u8; BLCKSZ]) -> T,
    ) -> Result<T, SiftError> {
        let (page_type, generation, part_id) = expect;
        let (mut buf, mut page) = (0i32, ptr::null_mut());
        unsafe {
            sift_f2_pg_blk_read_try(self.rel, blk, BUFFER_LOCK_SHARE, &mut buf, &mut page)?;
            let out = sift_f2_pg_page_expect_try(self.rel, page, blk, page_type, generation, part_id)
                .map(|()| read(&*page.cast()));
            sift_f2_pg_buf_unlock_release(buf);
            out
        }
    }

    pub fn chain(&mut self, part_id: u64, mut blk: u32, page_type: u16) -> Result<(), SiftError> {
        for _ in 0..CHAIN_WALK_MAX {
            crate::leaf::check_interrupts()?;
            if blk == INVALID_BLOCK_NUMBER {
                return Ok(());
            }
            let (found, link) = self.read_page(blk, (page_type, 0, part_id as u32), |page| {
                let data = &page[SIFT_PAGE_HDR_SIZE..];
                if page_type == SIFT_PT_L0_SLAB {
                    (slab_page_oldest(page, to_fxid), L0SlabPageHeader::decode(data).map(|h| h.link_blk))
                } else {
                    (pend_del_page_oldest(page, to_fxid), PendDelPageHeader::decode(data).map(|h| h.link_blk))
                }
            })?;
            self.note(found);
            blk = link?;
        }
        self.note(None);
        Ok(())
    }

    pub fn slab(&mut self, part_id: u64, head: u32) -> Result<(), SiftError> {
        if head == INVALID_BLOCK_NUMBER || !unsafe { sift_l0_slab_is_dir(self.rel, part_id, head) } {
            return self.chain(part_id, head, SIFT_PT_L0_SLAB);
        }
        unsafe { sift_l0_dir_pages(self.rel, part_id, head, dir_page_oldest_cb, ptr::from_mut(self).cast()) };
        Ok(())
    }

    pub fn partition(&mut self, e: &CSiftPartitionEntry) -> Result<(), SiftError> {
        unsafe {
            let mut tail: CSiftPartTailView = FromZeros::new_zeroed();
            part_tail_read_inner(self.rel, &*ptr::from_ref(e).cast::<SiftPartitionEntry>(), &mut tail)?;
            self.slab(e.part_id, tail.l0_head)?;
            self.chain(e.part_id, tail.pd_head, SIFT_PT_PEND_DEL)?;
            if tail.has_col_delta {
                self.note(sift_rs_col_delta_oldest(self.rel, ptr::from_ref(e).cast())?);
            }
            let (mut cur, mut page): (CSiftSourceCursor, CSiftSourcePage) =
                (FromZeros::new_zeroed(), FromZeros::new_zeroed());
            sift_source_begin(&mut cur, ptr::from_ref(e).cast());
            let mut result = Ok(());
            while result.is_ok() && sift_source_next(self.rel, ptr::from_ref(e).cast(), &mut cur, &mut page) {
                result = page.parts[..page.n as usize]
                    .iter()
                    .try_for_each(|d| self.part(e.part_id, &*ptr::from_ref(d).cast::<CSiftPartDesc>()));
            }
            sift_source_close(&mut cur);
            result
        }
    }

    fn part(&mut self, part_id: u64, d: &CSiftPartDesc) -> Result<(), SiftError> {
        let mut rows = u32::from(d.flags) & SIFT_PART_FLAG_UNFROZEN != 0;
        if rows && fxid_is_normal(d.min_xid) {
            self.note(Some(d.min_xid));
            rows = false;
        }
        let marks = d.dv_blk != INVALID_BLOCK_NUMBER && self.marks_hide_oldest(d)?;
        if rows || marks {
            self.pinned_part(part_id, d, (rows, marks))?;
        }
        Ok(())
    }

    fn marks_hide_oldest(&mut self, d: &CSiftPartDesc) -> Result<bool, SiftError> {
        let header = self.read_page(d.dv_blk, (SIFT_PT_DELVEC, d.dv_gen, SIFT_PART_ID_ANY), |page| {
            DvHeader::decode(&page[SIFT_PAGE_HDR_SIZE..])
        })??;
        if header.magic != SIFT_DV_MAGIC {
            self.note(None);
            return Ok(false);
        }
        if header.flags & SIFT_DV_FLAG_ALL_SETTLED != 0 {
            return Ok(false);
        }
        self.note(Some(header.xid_min));
        Ok(!fxid_is_normal(header.xid_min))
    }

    fn pinned_part(&mut self, part_id: u64, d: &CSiftPartDesc, (rows, marks): (bool, bool)) -> Result<(), SiftError> {
        unsafe {
            let mut opened = ptr::null_mut();
            sift_r3_pin_open(
                self.rel,
                store_open_impl(self.rel)?,
                ptr::from_ref(d).cast(),
                part_id as u32,
                true,
                &mut opened,
            )?;
            let held = hold_pin_try(opened)?;
            let pin = &*held.cast::<CSiftF2PartPin>();
            for g in 0..(*pin.part).hdr.ngranules {
                crate::leaf::check_interrupts()?;
                let granule = &*pin.gdir.add(g as usize);
                if rows && granule.flags & SIFT_GDESC_ALL_FROZEN == 0 {
                    self.note(Some(granule.min_xid).filter(|&xid| fxid_is_normal(xid)));
                }
                if marks {
                    let dv = result_out(ptr::null(), |out| sift_r3_pin_dv_granule(self.rel, held, g, out))?;
                    for k in 0..dv.as_ref().map_or(0, |dv| dv.ndead.max(0) as usize) {
                        let xmax = (*(*dv).xmax.add(k)).xmax;
                        if xid_is_normal(xmax) {
                            self.note(Some(to_fxid(xmax)));
                        }
                    }
                }
            }
            sift_f2_pin_unhold(held.cast());
            Ok(())
        }
    }
}

unsafe extern "C" fn dir_page_oldest_cb(ctx: *mut c_void, _blk: u32, page: *const c_char) {
    let (oldest, page) = unsafe { (&mut *ctx.cast::<Oldest>(), &*page.cast::<[u8; BLCKSZ]>()) };
    oldest.note(slab_page_oldest(page, to_fxid));
}

fn to_fxid(xid: u32) -> u64 {
    xid_fxid_at(unsafe { sift_f2d_read_next_fxid() }, xid)
}

/// `relfrozenxid` of a table as a full transaction id, or 0 for a relation that has none.
pub fn table_frozen_fxid(rel: *mut HostRel) -> Result<u64, SiftError> {
    let mut io = CSiftF2PgIo { p0: rel.cast(), ..Default::default() };
    d2_op(22, &mut io)?;
    let next = CFullTransactionId { value: unsafe { sift_f2d_read_next_fxid() } };
    Ok(if xid_is_normal(io.a) { sift_vac_cutoff_fx(next, io.a).value } else { 0 })
}

/// Reports a partition that still needs a transaction older than the `relfrozenxid` of its table.
pub fn check_partition_oldest(rel: *mut HostRel, e: &SiftPartitionEntry) -> Result<(), SiftError> {
    let part_id = e.part_id;
    let frozen = table_frozen_fxid(rel)?;
    if frozen == 0 {
        return Ok(());
    }
    let Some(e) = crate::leaf::find_manifest_entry_res(rel, part_id, e.key_lo.as_ptr())? else {
        return Ok(());
    };
    let mut oldest = Oldest::below(rel, u64::MAX);
    oldest.partition(&e)?;
    if !oldest.certain {
        return Err(cd_corrupt_err(rel, &format!("Partition {part_id} does not tell its oldest transaction id.")));
    }
    if oldest.xid < frozen {
        return Err(cd_corrupt_err(
            rel,
            &format!(
                "Partition {part_id} needs transaction {}, and relfrozenxid of the table is {}. VACUUM (FREEZE) repairs it.",
                oldest.xid as u32, frozen as u32
            ),
        ));
    }
    Ok(())
}
