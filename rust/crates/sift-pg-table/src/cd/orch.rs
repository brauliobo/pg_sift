use crate::cd::compact::{
    CSiftColDeltaBatch, CSiftColDeltaPageSource, SiftColDeltaCarryRs, sift_col_delta_carry_begin,
    sift_rs_col_delta_carry_end, sift_rs_col_delta_carry_feed,
};
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::leaf::cd_disk::{DiskChainRs, cd_anchor_none, cd_disk_release_and_free, disk_writer};
use crate::types::CSiftPartitionEntry;
use core::{ffi::c_void, ptr};
use sift_pg_core::sys::common::CFullTransactionId;

struct CarryPages {
    disk: DiskChainRs,

    anchor: CSiftColDeltaAnchor,
    next: u64,
}
unsafe extern "C" fn chain_out_page_cb(ctx: *mut c_void, p: *mut CSiftColDeltaBatch) {
    unsafe {
        let o = &mut *ctx.cast::<CarryPages>();
        let anchor = ptr::from_mut(&mut o.anchor);
        o.disk.capture = anchor;
        let writer = disk_writer(&mut o.disk);
        crate::host::sift_col_delta_chain_append(ptr::from_ref(&writer).cast(), anchor.cast(), p, o.next, u32::MAX);
    }
}
impl CarryPages {
    fn emit(&mut self, p: &mut CSiftColDeltaBatch) -> Result<(), sift_host::SiftError> {
        let (p1, p3) = (chain_out_page_cb as *mut c_void, ptr::from_mut(p).cast());
        let p2 = ptr::from_mut(self).cast();
        crate::leaf::cd_callback_op(&mut crate::leaf::CSiftF2PgIo { a: 6, p1, p2, p3, ..Default::default() })
    }
}
pub struct CarryChain {
    output: CarryPages,
    carry: Option<SiftColDeltaCarryRs>,
}
impl core::fmt::Debug for CarryChain {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CarryChain").field("carry", &self.carry).finish()
    }
}
impl CarryChain {
    pub unsafe fn new(rel: &sift_abi::HostRel, entry: &CSiftPartitionEntry) -> Self {
        let disk = DiskChainRs::new(rel, entry, None);
        Self {
            output: CarryPages { disk, anchor: cd_anchor_none(), next: 0 },
            carry: Some(unsafe { sift_col_delta_carry_begin() }),
        }
    }
    pub fn anchor(&self) -> &CSiftColDeltaAnchor {
        &self.output.anchor
    }
    pub fn set_prefix(&mut self, a: CSiftColDeltaAnchor) {
        self.output.anchor = a;
    }
    pub fn disk(&mut self) -> &mut DiskChainRs {
        &mut self.output.disk
    }
    pub unsafe fn feed(
        &mut self,
        p: &[u8],
        src: &CSiftColDeltaPageSource,
        next: CFullTransactionId,
        rm: Option<&mut super::fold_store::PgFoldStore>,
    ) {
        let o = &mut self.output;
        if src.npages > 0 {
            o.disk.gen_next =
                unsafe { sift_pg_base::pg::externs::sift_manifest_new_gen(o.disk.rel, src.npages as u32) };
            o.disk.gen_left = src.npages as u32;
        }
        o.next = next.value;

        unsafe {
            crate::common::tbl_pg_void(ptr::null_mut(), || {
                let carry = self
                    .carry
                    .as_mut()
                    .ok_or_else(|| sift_host::SiftError::invariant("cannot feed a sealed delta chain"))?;
                sift_rs_col_delta_carry_feed(&mut |page| o.emit(page), carry, p, src, next.value, rm)
            });
        }
    }
    pub unsafe fn seal(&mut self) {
        if let Some(carry) = self.carry.take() {
            unsafe {
                crate::common::tbl_pg_void(ptr::null_mut(), || {
                    sift_rs_col_delta_carry_end(&mut |page| self.output.emit(page), carry)
                });
            }
        }
    }
    pub unsafe fn finish(mut self, published: bool) {
        unsafe { cd_disk_release_and_free(self.disk(), !published) }
    }
}
