use crate::leaf::vm::*;
use sift_pg_base::host_result;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{LockMode, PartLock};
use sift_pg_base::zero::FromZeros;
use sift_table_am::vm_sweep::{VmMetaSnap, VmPartDescInfo, VmPartitionSnap};
fn vm_cd_newest(rel: &HostRel, ent: &SiftPartitionEntry) -> Result<Option<u64>, SiftError> {
    unsafe {
        if (ent.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0 {
            return Ok(Some(0));
        }
        let a_raw = read_col_delta_inner(rel, ent)?;
        let a: CSiftColDeltaAnchor = core::ptr::read((&raw const a_raw).cast());
        if !crate::leaf::cd_disk::cd_anchor_sane(&a) {
            return Ok(None);
        }
        if a.delta_head_blkno == INVALID_BLOCK_NUMBER {
            return Ok(Some(0));
        }
        let mut d = CdDiskReader {
            rel: rel.as_ptr(),
            part_id: ent.part_id as u32,
            snap_manifest_ver: 0,
            head_mask: ptr::null_mut(),
        };
        let r = sift_col_delta_disk_reader(&mut d);
        let mut hi = a.max_xid;
        let mut page = vec![0u8; BLCKSZ];
        let (mut blk, mut ok) = (a.delta_head_blkno, true);
        if (a.flags & SIFT_CDLA_INDEXED_DIR) != 0 {
            let _guard = StructReadGuard::begin(rel)?;
            if (ent.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 {
                let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
                let ok_tv = part_tail_read_chain_inner(rel, ent, 0, 0, &mut tv)?;
                let tv_cd: CSiftColDeltaAnchor = core::ptr::read(ptr::from_ref(&tv.col_delta).cast());
                if !ok_tv || !tv.has_col_delta || tv_cd.delta_head_blkno != a.delta_head_blkno {
                    ok = false;
                }
            }
            let mut seen = 0u32;
            while ok && blk != INVALID_BLOCK_NUMBER {
                let rd = (r.read_dir)(r.ctx, blk, page.as_mut_ptr().cast());
                let chk = sift_cddir_page_check(page.as_ptr().cast());
                if seen >= u32::from(a.npages) || !rd.is_null() || !chk.is_null() {
                    ok = false;
                    break;
                }
                let dh = page.as_ptr().add(SIFT_PAGE_HEADER_SIZE).cast::<CSiftColDeltaDirHdr>().read_unaligned();
                hi = hi.max(dh.max_xid);
                blk = dh.next_dir_blk;
                seen += 1;
            }
        } else {
            for _ in 0..a.npages {
                if blk == INVALID_BLOCK_NUMBER
                    || !(r.read)(r.ctx, blk, page.as_mut_ptr().cast()).is_null()
                    || !sift_col_delta_page_check(page.as_ptr()).is_null()
                {
                    ok = false;
                    break;
                }
                let ph = page.as_ptr().add(SIFT_PAGE_HEADER_SIZE).cast::<CSiftColDeltaPageData>().read_unaligned();
                hi = hi.max(ph.max_xid);
                blk = ph.prev_blk;
            }
        }
        Ok(ok.then_some(hi))
    }
}
pub fn maint_step_info(cap: u64, act: &mut bool, sp: &mut bool, bytes: &mut u64) {
    *act = sift_maint_step_active();
    *sp = sift_maint_step_spent(cap);
    *bytes = sift_maint_step_bytes();
}
#[derive(Default)]
pub(crate) struct VmHostCtx<'a> {
    store: Option<PgRef<'a, CSiftF2Store>>,
    plan_parts: Vec<SiftPartDesc>,
}
impl<'a> VmHostCtx<'a> {
    pub(crate) fn begin(&mut self) {
        self.plan_parts.clear();
    }
    pub(crate) fn partition(
        &mut self,
        rel: &'a HostRel,
        ent: &SiftPartitionEntry,
    ) -> Result<VmPartitionSnap, SiftError> {
        unsafe {
            let mut out = VmPartitionSnap::default();
            let store = match self.store {
                Some(store) => store,
                None => {
                    let store = PgRef::from_raw(store_open_impl(rel.as_ptr())?)
                        .ok_or_else(|| SiftError::invariant("missing sweep store"))?;
                    self.store = Some(store);
                    store
                }
            };
            let mut cur = SiftPartitionEntry::default();
            let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
            let mut parts = {
                let _lock = PartLock::Change.of(rel, ent.part_id).hold(LockMode::SHARE)?;
                sift_r3_del_manifest_find_entry_try(
                    rel.as_ptr(),
                    ent.part_id,
                    ent.key_lo.as_ptr(),
                    (&raw mut cur).cast(),
                    &mut out.found,
                )?;
                if !out.found {
                    return Ok(out);
                }
                part_tail_read_inner(rel, &cur, &mut tv)?;
                read_parts_vec(rel, &cur, None, None, None, None)?.unwrap_or_default()
            };
            let newest = vm_cd_newest(rel, &cur)?;
            out.has_col_delta = tv.has_col_delta;
            out.col_delta_ok = newest.is_some();
            out.col_delta_newest = newest.unwrap_or_default();
            out.part_desc_bytes = size_of_val(parts.as_slice());
            if tv.l0_head != INVALID_BLOCK_NUMBER {
                let tmp = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                    sift_f2s3_chk_mcxt_create_try(c"sift vm unsettled".as_ptr(), output, eb)
                })?;
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(tmp);
                let tids = slab_tids(rel, cur.part_id, tv.l0_head, &(*store.as_ptr()).spec);
                drop(_old_mcxt);
                sift_mem_release_os(0);
                pg_mcxt_delete(tmp);
                out.l0_tids = tids?;
            }
            if tv.pd_head != INVALID_BLOCK_NUMBER {
                let mut nr: c_int = 0;
                let mut recs = ptr::null_mut();
                let mut pgs = ptr::null_mut();
                let mut npg: c_int = 0;
                sift_r3_pend_del_read_chain(
                    rel.as_ptr(),
                    cur.part_id,
                    tv.pd_head,
                    ptr::null_mut(),
                    &mut nr,
                    &mut pgs,
                    &mut npg,
                    ptr::null_mut(),
                    false,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut recs,
                )?;
                if nr > 0 && !recs.is_null() {
                    out.pd_tids = sift_pg_base::guard::opt_slice(recs, nr as usize).iter().map(|r| r.tid).collect();
                }
                if !recs.is_null() {
                    crate::host::pg_free(recs.cast());
                }
                if !pgs.is_null() {
                    crate::host::pg_free(pgs.cast());
                }
            }
            for d in &mut parts {
                let mut out_len = 0u32;
                sift_r3_dv_refresh_desc(rel.as_ptr(), ptr::from_mut(d).cast(), &mut out_len)?;
            }
            for (i, d) in parts.iter().enumerate() {
                out.parts.push(VmPartDescInfo {
                    tid_min: d.tid_min,
                    tid_max: d.tid_max,
                    max_xid: d.max_xid,
                    dv_max_xid: d.dv_max_xid,
                    flags: u32::from(d.flags),
                    part_id: cur.part_id as u32,
                    ext_flags: d.ext_flags,
                    has_dv: d.dv_blk != INVALID_BLOCK_NUMBER,
                    part_handle: self.plan_parts.len() + i,
                });
            }
            self.plan_parts.extend(parts);
            Ok(out)
        }
    }
    pub(crate) fn scan(
        &self,
        rel: &HostRel,
        handle: usize,
        part_id: u32,
        lo: u64,
        hi: u64,
        cb: &mut dyn FnMut(u64),
    ) -> Result<(), SiftError> {
        unsafe {
            let desc = self.plan_parts.get(handle).ok_or_else(|| SiftError::invariant("invalid VM part handle"))?;
            let mut pin_raw = ptr::null_mut();
            let store = self.store.ok_or_else(|| SiftError::invariant("missing sweep store"))?;
            sift_r3_pin_open(rel.as_ptr(), store.as_ptr(), ptr::from_ref(desc).cast(), part_id, false, &mut pin_raw)?;
            let held = PgRef::from_raw(pin_raw.cast()).ok_or_else(|| SiftError::invariant("missing sweep pin"))?;
            hold(Hold::Pin(held))?;
            let res = (|| -> Result<(), SiftError> {
                let pin = &*held.as_ptr();
                let ng = (*pin.part).hdr().ngranules;
                let gdir = pin.gdir;
                let mut tids = vec![0u64; SIFT_GRANULE_ROWS];
                for g in 0..ng {
                    let gd = &*gdir.add(g as usize);
                    host_result!(sift_f2_pg_vac_delay_point_try())?;
                    if (gd.tid_max >> 16) < lo || (gd.tid_min >> 16) >= hi {
                        continue;
                    }
                    sift_r3_pin_granule_tids(rel.as_ptr(), pin_raw, g, tids.as_mut_ptr())?;
                    for &t in tids.iter().take(usize::from(gd.nrows)) {
                        cb(t);
                    }
                }
                Ok(())
            })();
            sift_f2_pin_unhold(pin_raw.cast());
            res
        }
    }
}
pub(crate) fn vm_meta(rel: &HostRel) -> Result<VmMetaSnap, SiftError> {
    let m = crate::leaf::read_col_meta(rel)?;
    let sloc = crate::leaf::rel_locator(rel);
    let mut out = VmMetaSnap {
        next_vblock: m.next_vblock,
        ro_compat_flags: m.common.ro_compat_flags,
        next_xid: sift_f2d_read_next_fxid(),
        state_flags: m.state_flags,
        changes: [0; SIFT_VM_LOCK_SLOTS],
    };
    for (i, change) in out.changes.iter_mut().enumerate() {
        *change = sift_shm_tid_vm_changes(&sloc, i as u32, false)?;
    }
    Ok(out)
}
pub(crate) fn vm_read_page(
    rel: &HostRel,
    base: u64,
    vi: &mut [u64; SIFT_VM_WORDS_PER_PAGE],
    fr: &mut [u64; SIFT_VM_WORDS_PER_PAGE],
) -> Result<(), SiftError> {
    let mut vb = 0i32;
    let mut pg = ptr::null_mut::<u8>();
    let mut vio = CSiftF2PgIo {
        p0: rel.as_ptr().cast(),
        p1: ptr::from_mut(&mut vb).cast(),
        p2: ptr::from_mut(&mut pg).cast(),
        u0: base,
        a: 7,
        ..Default::default()
    };
    vm_op(&mut vio)?;
    if vio.b0 {
        let words = unsafe { &*pg.add(SIFT_PAGE_HEADER_SIZE).cast::<[u64; SIFT_VM_WORDS_PER_PAGE]>() };
        const EVEN_MASK: u64 = 0x5555_5555_5555_5555;
        for (w, &word) in words.iter().enumerate() {
            vi[w] = word & EVEN_MASK;
            fr[w] = (word >> 1) & EVEN_MASK;
        }
        vm_op(&mut CSiftF2PgIo {
            p0: rel.as_ptr().cast(),
            p1: ptr::from_mut(&mut vb).cast(),
            a: 6,
            ..Default::default()
        })?;
    }
    Ok(())
}
pub(crate) fn vm_lock_stripes(
    rel: &HostRel,
    want_mask: u32,
    changes: &[u64; SIFT_VM_LOCK_SLOTS],
) -> Result<u32, SiftError> {
    let sloc = crate::leaf::rel_locator(rel);
    let mut lkd = 0u32;
    for i in 0..SIFT_VM_LOCK_SLOTS as u32 {
        if (want_mask & (1u32 << i)) == 0 {
            continue;
        }
        let mut vio = CSiftF2PgIo { p0: rel.as_ptr().cast(), a: 8, b: i, ..Default::default() };
        vm_op(&mut vio)?;
        if vio.b0 {
            if sift_shm_tid_vm_changes(&sloc, i, false)? == changes[i as usize] {
                lkd |= 1u32 << i;
            } else {
                vm_op(&mut CSiftF2PgIo { p0: rel.as_ptr().cast(), a: 9, b: i, ..Default::default() })?;
            }
        }
    }
    Ok(lkd)
}
pub(crate) fn vm_set_and_unlock(
    rel: &HostRel,
    base: u64,
    flags: u8,
    horizon: u32,
    idx: &[u16],
    bits: &[u64],
    locked_mask: u32,
) -> Result<(), SiftError> {
    if idx.len() != bits.len() || idx.len() > SIFT_VM_WORDS_PER_PAGE {
        return Err(SiftError::invariant("invalid VM word batch"));
    }
    if !idx.is_empty() {
        vm_op(&mut CSiftF2PgIo {
            p0: rel.as_ptr().cast(),
            cp0: idx.as_ptr().cast(),
            cp1: bits.as_ptr().cast(),
            u0: base,
            u1: u64::from(flags),
            a: 10,
            b: horizon,
            c: idx.len() as u32,
            ..Default::default()
        })?;
    }
    for i in 0..SIFT_VM_LOCK_SLOTS as u32 {
        if (locked_mask & (1u32 << i)) != 0 {
            vm_op(&mut CSiftF2PgIo { p0: rel.as_ptr().cast(), a: 9, b: i, ..Default::default() })?;
        }
    }
    Ok(())
}
/* ---- SIFT_TESTING SQL helper: sift_rs_test_vm_lease_fill ---- */
#[cfg(feature = "testing")]
mod test_vm_lease {
    use crate::host::{sift_shm_tid_lease_acquire, sift_shm_tid_lease_release, sift_tid_dyn_test_disable};
    use crate::leaf::vm::*;
    use core::cell::RefCell;
    use sift_abi::{SiftErrBuf, SiftStatus};
    use sift_pg_base::abi::consts::SIFT_SHM_TID_LEASES;
    struct LeaseFillState {
        reg: bool,
        filled: Vec<(c_int, u64)>,
    }
    sift_pg_base::pg_backend_local! {
        static LEASE_FILL: RefCell<LeaseFillState> = const {
            RefCell::new(LeaseFillState { reg: false, filled: Vec::new() })
        };
    }
    extern "C" fn unfill_cb(_c: c_int, _a: usize) {
        LEASE_FILL.with(|cell| {
            let mut st = cell.borrow_mut();
            st.filled.drain(..).rev().for_each(sift_shm_tid_lease_release);
        });
        sift_tid_dyn_test_disable(false);
    }
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sift_rs_test_vm_lease_fill(
        n: c_int,
        out_nfilled: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        {
            let _f = || {
                let lim = n.clamp(0, SIFT_SHM_TID_LEASES as i32) as usize;
                if LEASE_FILL.with(|cell| !core::mem::replace(&mut cell.borrow_mut().reg, true)) {
                    unsafe { sift_shm_register_before_exit(unfill_cb, 0) };
                }
                if n >= SIFT_SHM_TID_LEASES as i32 {
                    sift_tid_dyn_test_disable(true);
                }
                let filled = || LEASE_FILL.with(|cell| cell.borrow().filled.len());
                while filled() < lim {
                    let loc = RelFileLocator { spc_oid: 1, db_oid: 2, rel_number: 4_000_000 + filled() as u32 };
                    let Some(lease) = sift_shm_tid_lease_acquire(&loc)? else {
                        break;
                    };
                    LEASE_FILL.with(|cell| cell.borrow_mut().filled.push(lease));
                }
                unsafe { *out_nfilled = filled() as i32 };
                Ok(())
            };
            unsafe { sift_pg_base::guard::run_ffi(err, _f) }
        }
    }
}
