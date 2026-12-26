//! Pure Rust Format 1 bulk load parallel group-writer & shared-memory ring
//! orchestration (replacing `load_*_c`, `ring_*_c`, `case 264`).

use crate::abi::consts::{EXCLUSIVE_LOCK, SHARE_LOCK};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use sift_abi::ffi::CItemPointerData;
use sift_host::SiftError;

pub(crate) use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;
use crate::f1_dml::c_prims::{
    MemoryContextSwitchTo, f1_stor_a, f1_stor_b, f1_tup, f1_xact, mcxt_create_small, mcxt_delete,
    mcxt_reset, ptr_at, rd_at, rel_off, wr_at,
};
use crate::f1_dml::core_ops::dir_backpressure_rs;
use crate::f1_dml::core_orch::tbl_rel_impl;
use crate::f1_dml::leaf::{
    LOAD_MAX_GROUPS, LOAD_MAX_UNITS, LOAD_PARALLEL_BYTES, LOAD_PUBLISH, LOAD_RING_ROOM,
    LOAD_RING_UNITS, LOAD_SBS, Q_F1_GUC_VAL, SIFT_SB_PAGES, SIFT_TBL_MAX_OFF, SIFT_TBL_VBLOCKS_SB,
};
use crate::f1_dml::seg_layout::{
    CSealWriter, layout_of_rs, layout_policy_rs, seal_flush_rs, tbl_col_format_rs,
};
use crate::flip2_f1::batch::{sift_cbatch_create, sift_cbatch_reset};
use crate::r3_core_ffi::memtrack::sift_mem_budget_bytes;
use crate::r3_core_ffi::small_pg::sift_wait_event;
use crate::r3_f1_ct_ffi::CSiftSegEntry;
use crate::r3_f1_ct_ffi::f1_store_entry_ffi::sift_dir_reload;
use crate::r3_f1_ct_ffi::tbl_maint_load::{
    sift_rs_f1_load_ring_nslots, sift_rs_f1_load_share_units,
};
use crate::r3_tbl2_ffi::tbl_leaf::{Q_REL_OID, tbl_q};

pub(crate) const SIFT_LOAD_LOCK_BLKNO: u64 = 5;
pub(crate) const SIFT_ACTIVE_LOCK_BLKNO: u64 = 2;
const SIFT_WAIT_LOAD_RING: c_int = 3;
#[cfg(feature = "testing")]
const SIFT_TEST_PHASE_TBL_LOAD: i64 = 68;
#[cfg(feature = "testing")]
const SIFT_TEST_PHASE_TBL_PUBLISH: i64 = 69;
#[cfg(feature = "testing")]
const SIFT_TEST_PHASE_TBL_STOP: i64 = 70;

unsafe extern "C" {
    pub(crate) static max_parallel_maintenance_workers: c_int;
    #[cfg(feature = "testing")]
    pub(crate) static sift_test_load_publish: c_int;
    #[cfg(feature = "testing")]
    pub(crate) static sift_test_load_reap_late: bool;
    #[cfg(feature = "testing")]
    pub(crate) static sift_tbl_vblock_floor: c_int;
}

#[inline]
pub(crate) fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}

#[inline]
pub(crate) fn load_parallel_bytes_rs() -> usize {
    #[cfg(feature = "testing")]
    {
        let v = crate::r3_f1_ct_ffi::tbl_maint_load::sift_test_load_unit_bytes
            .load(core::sync::atomic::Ordering::Relaxed);
        if v > 0 {
            return (v as usize) * 1024 * (LOAD_SBS as usize);
        }
    }
    LOAD_PARALLEL_BYTES
}

#[inline]
fn load_publish_threshold() -> usize {
    #[cfg(feature = "testing")]
    {
        let v = unsafe { sift_test_load_publish };
        if v > 0 {
            return v as usize;
        }
    }
    LOAD_PUBLISH as usize
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CLoadRun {
    pub common: [u8; 44],
    pub _pad0: u32,
    pub first: u64,
    pub xid: u32,
    pub limit_kb: c_int,
    pub vers: bool,
    pub _pad1: [u8; 3],
    pub units: c_int,
    pub per: c_int,
    pub urows: [u32; LOAD_MAX_UNITS],
    pub uoff: [usize; LOAD_MAX_UNITS + 1],
}

impl Default for CLoadRun {
    fn default() -> Self {
        Self {
            common: [0; 44],
            _pad0: 0,
            first: 0,
            xid: 0,
            limit_kb: 0,
            vers: false,
            _pad1: [0; 3],
            units: 0,
            per: 0,
            urows: [0; LOAD_MAX_UNITS],
            uoff: [0; LOAD_MAX_UNITS + 1],
        }
    }
}

#[repr(C)]
pub(crate) struct CLoadRec {
    pub len: u32,
    pub cid: u32,
}

#[repr(C)]
pub(crate) struct CLoadShared {
    pub run: CLoadRun,
    pub ngroups: c_int,
    pub next: AtomicU32,
}

#[repr(C)]
pub(crate) struct CLoadSlot {
    pub claim: AtomicU64,
    pub done: AtomicU32,
    pub _pad: u32,
    pub run: CLoadRun,
    pub segs: [CSiftSegEntry; LOAD_MAX_GROUPS],
}

#[repr(C)]
pub(crate) struct CLoadRing {
    pub common: [u8; 44],
    pub cv: [u8; 12],
    pub closed: AtomicU32,
    pub nslots: c_int,
    pub cap: usize,
    pub data_off: usize,
}

pub(crate) struct LoadRingLeader {
    pub ldr: *mut c_void,
    pub rg: *mut CLoadRing,
    pub participants: c_int,
    pub head: u64,
    pub tail: u64,
    pub seq: u32,
    pub segs: Vec<CSiftSegEntry>,
}

#[repr(C)]
pub(crate) struct CDirChange {
    pub fn_cb: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void),
    pub arg: *mut c_void,
    pub release: *const c_void,
    pub nrelease: c_int,
    pub extra: c_int,
    pub immediate: bool,
    pub _pad0: [u8; 3],
    pub nadd: c_int,
    pub chain_below: u32,
    pub chain_below_mode: c_int,
    pub chain_deferred: *mut bool,
}

impl CDirChange {
    pub(crate) fn new(
        fn_cb: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void),
        arg: *mut c_void,
        nadd: c_int,
    ) -> Self {
        Self {
            fn_cb,
            arg,
            release: ptr::null(),
            nrelease: 0,
            extra: 0,
            immediate: false,
            _pad0: [0; 3],
            nadd,
            chain_below: 0,
            chain_below_mode: 0,
            chain_deferred: ptr::null_mut(),
        }
    }
}

#[repr(C)]
pub(crate) struct CPublished {
    pub segs: *const CSiftSegEntry,
    pub n: c_int,
}

pub(crate) unsafe extern "C" fn load_pub_cb(
    m: *mut c_void,
    d: *mut c_void,
    _x: *mut c_void,
    arg: *mut c_void,
) {
    // SAFETY: appends published segments into directory and updates meta counters.
    unsafe {
        let p = &*arg.cast::<CPublished>();
        let nsegs = rd_at::<c_int>(d, 4);
        let segs = ptr_at(d, 8).cast::<CSiftSegEntry>();
        let mut ndocs: u64 = rd_at(m, 32);
        let mut sum_dl: u64 = rd_at(m, 40);
        for i in 0..(p.n.max(0) as usize) {
            let s = *p.segs.add(i);
            *segs.add(nsegs as usize + i) = s;
            ndocs += s.ndocs;
            sum_dl += s.sum_dl;
        }
        wr_at(d, 4, nsegs + p.n);
        wr_at(m, 32, ndocs);
        wr_at(m, 40, sum_dl);
    }
}

pub(crate) unsafe extern "C" fn reserve_vb_cb(
    m: *mut c_void,
    _d: *mut c_void,
    _x: *mut c_void,
    arg: *mut c_void,
) {
    // SAFETY: updates `SIFT_TBL_NEXT_VBLOCK(m)` (offset 40).
    unsafe {
        let end = *arg.cast::<u64>();
        let cur: u64 = rd_at(m, 40);
        if end > cur {
            wr_at(m, 40, end);
        }
    }
}

#[inline]
pub(crate) unsafe fn ring_slot(rg: *mut CLoadRing, idx: usize) -> *mut CLoadSlot {
    // SAFETY: `slots` immediately follows `CLoadRing` header.
    unsafe { rg.add(1).cast::<CLoadSlot>().add(idx) }
}

#[inline]
pub(crate) unsafe fn ring_slot_rows(rg: *mut CLoadRing, idx: usize) -> *mut u8 {
    // SAFETY: `data_off + idx * cap` lies within DSM ring allocation.
    unsafe { rg.cast::<u8>().add((*rg).data_off + idx * (*rg).cap) }
}

pub(crate) fn ring_room_rs(st: *mut c_void, pending: c_int) -> bool {
    let dir: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
    let nsegs: c_int = unsafe { rd_at(dir, crate::f1_dml::c_prims::dir_off::NSEGS) };
    let max_segs = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 1) as c_int;
    !dir_backpressure_rs(st) && nsegs + pending + LOAD_RING_ROOM <= max_segs
}

pub(crate) fn load_write_group_rs(
    r: &CLoadRun,
    rows: *const u8,
    rel: *mut c_void,
    g: c_int,
    seg_out: &mut CSiftSegEntry,
) -> Result<(), SiftError> {
    let st = tbl_rel_impl(rel)?;
    let l = layout_of_rs(rel, st)?;
    let desc = f1_tup(19, &[rel], &[], 0, 0)?.u[0] as usize as *mut c_void;
    let natts = f1_tup(20, &[desc], &[], 0, 0)?.u[0] as usize;
    let cx = f1_xact(22, &[ptr::null_mut()], &[], 1)?.u[0] as usize as *mut c_void;
    let rowcx = mcxt_create_small(cx, c"sift_table load row")?;
    let old = unsafe { MemoryContextSwitchTo(cx) };
    let res = (|| -> Result<(), SiftError> {
        let schema: *const c_void = unsafe { rd_at(l.cast(), 0) };
        let pol = layout_policy_rs(rel, l.cast())?;
        let batch = unsafe { sift_cbatch_create(cx.cast(), schema.cast()) };
        let budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 2);
        let mut sw = CSealWriter {
            rel,
            l: l.cast(),
            policy: pol,
            cxt: cx,
            batch: batch.cast(),
            wt: ptr::null_mut(),
            w: ptr::null_mut(),
            expect: (LOAD_SBS as u64) * (r.limit_kb as u64) * 1024,
            format: tbl_col_format_rs(r.vers),
            _pad: 0,
            budget,
        };
        let mut values = vec![0u64; natts.max(1)];
        let mut isnull = vec![false; natts.max(1)];
        #[cfg(feature = "testing")]
        let _ = f1_xact(29, &[], &[], SIFT_TEST_PHASE_TBL_LOAD)?;
        let u_start = (g * r.per) as usize;
        let u_end = (r.units as usize).min(((g + 1) * r.per) as usize);
        for u in u_start..u_end {
            let vblock = r.first + (u as u64) * u64::from(SIFT_TBL_VBLOCKS_SB);
            let mut p = unsafe { rows.add(r.uoff[u]) };
            let _ = f1_xact(24, &[], &[], 0)?;
            unsafe {
                sift_cbatch_reset(sw.batch.cast(), (vblock / u64::from(SIFT_SB_PAGES)) as u32)
            };
            for n in 0..r.urows[u] {
                let rec = unsafe { &*p.cast::<CLoadRec>() };
                let tup_hdr = unsafe { p.add(size_of::<CLoadRec>()) };
                let tup_len = rec.len - size_of::<CLoadRec>() as u32;
                #[repr(C)]
                struct HeapTupleDataRs {
                    t_len: u32,
                    t_self: CItemPointerData,
                    _pad: u16,
                    t_table_oid: u32,
                    t_data: *mut c_void,
                }
                let mut htd = HeapTupleDataRs {
                    t_len: tup_len,
                    t_self: CItemPointerData::new(0, 0),
                    _pad: 0,
                    t_table_oid: 0,
                    t_data: tup_hdr.cast_mut().cast(),
                };
                let tid = CItemPointerData::new(
                    (vblock + u64::from(n / SIFT_TBL_MAX_OFF)) as u32,
                    (n % SIFT_TBL_MAX_OFF + 1) as u16,
                );
                let mut col_row = [0u8; 32];
                unsafe { MemoryContextSwitchTo(rowcx) };
                let step = (|| -> Result<(), SiftError> {
                    let _ = f1_tup(
                        9,
                        &[
                            (&raw mut htd).cast(),
                            desc,
                            values.as_mut_ptr().cast(),
                            isnull.as_mut_ptr().cast(),
                        ],
                        &[],
                        0,
                        0,
                    )?;
                    crate::f1_dml::datum_io::row_in_rs(
                        l.cast(),
                        desc,
                        tid,
                        values.as_ptr().cast(),
                        isnull.as_ptr(),
                        col_row.as_mut_ptr().cast(),
                    )?;
                    if r.vers {
                        let _ = f1_stor_b(
                            2,
                            &[sw.batch, col_row.as_mut_ptr().cast()],
                            &[u64::from(r.xid), u64::from(rec.cid)],
                            0,
                        )?;
                    } else {
                        let _ = f1_stor_b(1, &[sw.batch, col_row.as_mut_ptr().cast()], &[], 0)?;
                    }
                    Ok(())
                })();
                unsafe { MemoryContextSwitchTo(cx) };
                let _ = mcxt_reset(rowcx);
                step?;
                p = unsafe { p.add(maxalign(rec.len as usize)) };
            }
            seal_flush_rs(&mut sw)?;
        }
        let _ = f1_stor_b(5, &[sw.w, (seg_out as *mut CSiftSegEntry).cast()], &[], 0)?;
        let _ = f1_stor_b(9, &[sw.wt], &[], 0)?;
        Ok(())
    })();
    unsafe { MemoryContextSwitchTo(old) };
    let _ = mcxt_delete(cx);
    res
}

pub(crate) fn ring_claim_rs(rg: *mut CLoadRing) -> Option<(*mut CLoadSlot, c_int)> {
    let nslots = unsafe { (*rg).nslots.max(0) as usize };
    for i in 0..nslots {
        let sl = unsafe { ring_slot(rg, i) };
        let mut c = unsafe { (*sl).claim.load(Ordering::Acquire) };
        while (c & 0xff) < ((c >> 8) & 0xff) {
            match unsafe {
                (*sl)
                    .claim
                    .compare_exchange_weak(c, c + 1, Ordering::AcqRel, Ordering::Acquire)
            } {
                Ok(_) => return Some((sl, (c & 0xff) as c_int)),
                Err(cur) => c = cur,
            }
        }
    }
    None
}

pub(crate) fn ring_write_rs(
    rg: *mut CLoadRing,
    sl: *mut CLoadSlot,
    g: c_int,
    rel: *mut c_void,
) -> Result<(), SiftError> {
    let idx = unsafe { sl.offset_from(ring_slot(rg, 0)) } as usize;
    let rows = unsafe { ring_slot_rows(rg, idx) };
    let run = unsafe { (*sl).run };
    let mut seg = CSiftSegEntry::default();
    load_write_group_rs(&run, rows, rel, g, &mut seg)?;
    unsafe { (*sl).segs[g as usize] = seg };
    let done = unsafe { (*sl).done.fetch_add(1, Ordering::AcqRel) } + 1;
    let need = ((unsafe { (*sl).claim.load(Ordering::Acquire) } >> 8) & 0xff) as u32;
    if done == need {
        let cv = unsafe { (&raw mut (*rg).cv).cast::<c_void>() };
        let _ = f1_xact(21, &[cv], &[], 4)?;
    }
    Ok(())
}

pub(crate) fn ring_reap_rs(
    rl: &mut LoadRingLeader,
    rel: *mut c_void,
    wait: bool,
) -> Result<bool, SiftError> {
    let rg = rl.rg;
    let nslots = unsafe { (*rg).nslots as u64 };
    let sl = unsafe { ring_slot(rg, (rl.tail % nslots) as usize) };
    let is_ready = || -> bool {
        let done = unsafe { (*sl).done.load(Ordering::Acquire) };
        let need = ((unsafe { (*sl).claim.load(Ordering::Acquire) } >> 8) & 0xff) as u32;
        done == need
    };
    if rl.tail == rl.head || (!wait && !is_ready()) {
        return Ok(false);
    }
    let cv = unsafe { (&raw mut (*rg).cv).cast::<c_void>() };
    let we = sift_wait_event(SIFT_WAIT_LOAD_RING as u32);
    let _ = f1_xact(21, &[cv], &[], 1)?;
    while !is_ready() {
        if let Some((other, g)) = ring_claim_rs(rg) {
            let _ = f1_xact(21, &[], &[], 3)?;
            ring_write_rs(rg, other, g, rel)?;
            let _ = f1_xact(21, &[cv], &[], 1)?;
            continue;
        }
        let _ = f1_xact(21, &[cv], &[u64::from(we)], 2)?;
    }
    let _ = f1_xact(21, &[], &[], 3)?;
    fence(Ordering::Acquire);
    let ng = ((unsafe { (*sl).claim.load(Ordering::Acquire) } >> 8) & 0xff) as usize;
    for i in 0..ng {
        rl.segs.push(unsafe { (*sl).segs[i] });
    }
    rl.tail += 1;
    Ok(true)
}

pub(crate) fn ring_publish_inline_rs(
    rl: &mut LoadRingLeader,
    rel: *mut c_void,
    st: *mut c_void,
) -> Result<bool, SiftError> {
    #[cfg(feature = "testing")]
    if unsafe { sift_test_load_reap_late } {
        let rg = rl.rg;
        let nslots = unsafe { (*rg).nslots as u64 };
        let cv = unsafe { (&raw mut (*rg).cv).cast::<c_void>() };
        let we = sift_wait_event(SIFT_WAIT_LOAD_RING as u32);
        for t in rl.tail..rl.head {
            let late = unsafe { ring_slot(rg, (t % nslots) as usize) };
            let _ = f1_xact(21, &[cv], &[], 1)?;
            while unsafe { (*late).done.load(Ordering::Acquire) }
                != ((unsafe { (*late).claim.load(Ordering::Acquire) } >> 8) & 0xff) as u32
            {
                let _ = f1_xact(21, &[cv], &[u64::from(we)], 2)?;
            }
            let _ = f1_xact(21, &[], &[], 3)?;
        }
    }
    while ring_reap_rs(rl, rel, false)? {}
    let st_cxt: *mut c_void = unsafe { rd_at(st, rel_off::CXT) };
    let dir_slot = unsafe { ptr_at(st, rel_off::DIR) };
    unsafe { sift_dir_reload(rel, dir_slot.cast(), st_cxt.cast()) };
    let mut pub_ok = true;
    if rl.segs.len() >= load_publish_threshold() {
        #[cfg(feature = "testing")]
        let _ = f1_xact(29, &[], &[], SIFT_TEST_PHASE_TBL_PUBLISH)?;
        let _ = f1_xact(
            0,
            &[rel],
            &[SIFT_ACTIVE_LOCK_BLKNO],
            i64::from(EXCLUSIVE_LOCK),
        )?;
        unsafe { sift_dir_reload(rel, dir_slot.cast(), st_cxt.cast()) };
        let dir: *const c_void = unsafe { rd_at(st, rel_off::DIR) };
        let nsegs: c_int = unsafe { rd_at(dir, crate::f1_dml::c_prims::dir_off::NSEGS) };
        let max_segs = tbl_q(Q_F1_GUC_VAL, ptr::null(), ptr::null(), 1) as c_int;
        if nsegs + rl.segs.len() as c_int > max_segs - 2 || dir_backpressure_rs(st) {
            let _ = f1_xact(
                1,
                &[rel],
                &[SIFT_ACTIVE_LOCK_BLKNO],
                i64::from(EXCLUSIVE_LOCK),
            );
            pub_ok = false;
        } else {
            let mut pb = CPublished {
                segs: rl.segs.as_ptr(),
                n: rl.segs.len() as c_int,
            };
            let ch = CDirChange::new(load_pub_cb, (&raw mut pb).cast(), pb.n);
            let upd = f1_stor_a(2, &[rel, (&raw const ch).cast_mut().cast()], &[], 0);
            let _ = f1_xact(
                1,
                &[rel],
                &[SIFT_ACTIVE_LOCK_BLKNO],
                i64::from(EXCLUSIVE_LOCK),
            );
            upd?;
            rl.segs.clear();
        }
    }
    Ok(pub_ok && ring_room_rs(st, rl.segs.len() as c_int + (rl.head - rl.tail) as c_int))
}

pub(crate) fn ring_start_rs(
    rel: *mut c_void,
    st: *mut c_void,
    cxt: *mut c_void,
    unit_kb: c_int,
    rows_buf: &[u8],
) -> Result<Option<(LoadRingLeader, *mut u8, usize)>, SiftError> {
    let nw = unsafe { max_parallel_maintenance_workers }.min((LOAD_MAX_GROUPS - 1) as c_int);
    let cap = (LOAD_RING_UNITS as usize) * (unit_kb as usize) * 1024 / 4 * 5;
    let maint_mem = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) as u64;
    let ns = sift_rs_f1_load_ring_nslots(nw, maint_mem, cap);
    let head = maxalign(size_of::<CLoadRing>() + (ns as usize) * size_of::<CLoadSlot>());
    let st_cxt: *mut c_void = unsafe { rd_at(st, rel_off::CXT) };
    let dir_slot = unsafe { ptr_at(st, rel_off::DIR) };
    unsafe { sift_dir_reload(rel, dir_slot.cast(), st_cxt.cast()) };
    if !ring_room_rs(st, 0)
        || f1_xact(2, &[rel], &[SIFT_LOAD_LOCK_BLKNO], i64::from(SHARE_LOCK))?.u[0] == 0
    {
        return Ok(None);
    }
    let old = unsafe { MemoryContextSwitchTo(cxt) };
    let start_res = (|| -> Result<Option<(LoadRingLeader, *mut u8, usize)>, SiftError> {
        let _ = f1_xact(9, &[], &[], 0)?;
        let ldr = f1_stor_a(21, &[], &[], 0)?.u[0] as usize as *mut c_void;
        let setup_ok = f1_stor_a(
            22,
            &[ldr, c"sift_tbl_load_ring_worker".as_ptr().cast_mut().cast()],
            &[(head + (ns as usize) * cap) as u64, size_of::<u64>() as u64],
            i64::from(nw),
        )?
        .u[0]
            != 0;
        if setup_ok {
            let rg: *mut CLoadRing = unsafe { rd_at(ldr, 24) };
            let relid = tbl_q(Q_REL_OID, rel, ptr::null(), 0) as u32;
            unsafe {
                ptr::write_bytes((&raw mut (*rg).common).cast::<u8>(), 0, 44);
                wr_at((&raw mut (*rg).common).cast(), 0, relid);
            }
            let cv = unsafe { (&raw mut (*rg).cv).cast::<c_void>() };
            let _ = f1_xact(21, &[cv], &[], 0)?;
            unsafe {
                (*rg).closed.store(0, Ordering::Release);
                (*rg).nslots = ns;
                (*rg).cap = cap;
                (*rg).data_off = head;
                for i in 0..(ns as usize) {
                    let sl = ring_slot(rg, i);
                    (*sl).claim.store(0, Ordering::Release);
                    (*sl).done.store(0, Ordering::Release);
                }
            }
            if f1_stor_a(24, &[ldr], &[], 0)?.u[0] > 0 {
                let pcxt: *const c_void = unsafe { rd_at(ldr, 0) };
                let launched: c_int = unsafe { rd_at(pcxt, 28) };
                let dst = unsafe { ring_slot_rows(rg, 0) };
                unsafe { ptr::copy_nonoverlapping(rows_buf.as_ptr(), dst, rows_buf.len()) };
                let rl = LoadRingLeader {
                    ldr,
                    rg,
                    participants: 1 + launched,
                    head: 0,
                    tail: 0,
                    seq: 0,
                    segs: Vec::with_capacity(16),
                };
                return Ok(Some((rl, dst, cap.min(i32::MAX as usize))));
            }
            let _ = f1_stor_a(26, &[ldr], &[], 0);
        }
        Ok(None)
    })();
    unsafe { MemoryContextSwitchTo(old) };
    match start_res {
        Ok(Some(v)) => Ok(Some(v)),
        other => {
            let _ = f1_xact(1, &[rel], &[SIFT_LOAD_LOCK_BLKNO], i64::from(SHARE_LOCK));
            other
        }
    }
}

fn take_shared_groups(
    sh: *mut CLoadShared,
    parts_p: *mut CSiftSegEntry,
    rel: *mut c_void,
) -> Result<(), SiftError> {
    let ng = unsafe { (*sh).ngroups };
    loop {
        let g = unsafe { (*sh).next.fetch_add(1, Ordering::AcqRel) } as c_int;
        if g >= ng {
            break;
        }
        let mut out_seg = CSiftSegEntry::default();
        load_write_group_rs(
            unsafe { &(*sh).run },
            unsafe { sh.add(1).cast() },
            rel,
            g,
            &mut out_seg,
        )?;
        unsafe { *parts_p.add(g as usize) = out_seg };
    }
    Ok(())
}

pub(crate) fn par_run_groups_rs(
    r: &mut CLoadRun,
    rows: &[u8],
    rel: *mut c_void,
    parts: c_int,
) -> Result<Vec<CSiftSegEntry>, SiftError> {
    let ng = unsafe {
        sift_rs_f1_load_share_units(
            r.units,
            rows.len(),
            load_parallel_bytes_rs(),
            parts,
            &mut r.per,
        )
    };
    r.xid = if r.vers {
        f1_xact(9, &[], &[], 0)?.u[0] as u32
    } else {
        0
    };
    let mut segs = vec![CSiftSegEntry::default(); ng as usize];
    let _ = f1_xact(0, &[rel], &[SIFT_LOAD_LOCK_BLKNO], i64::from(SHARE_LOCK))?;
    let mut ran_par = false;
    if parts > 1 && ng > 1 {
        let nw = (ng - 1).min(unsafe { max_parallel_maintenance_workers });
        let rowsz = r.uoff[r.units as usize];
        let _ = f1_xact(9, &[], &[], 0)?;
        let ldr = f1_stor_a(21, &[], &[], 0)?.u[0] as usize as *mut c_void;
        let setup_ok = f1_stor_a(
            22,
            &[ldr, c"sift_tbl_load_worker".as_ptr().cast_mut().cast()],
            &[
                (size_of::<CLoadShared>() + rowsz) as u64,
                (ng as usize * size_of::<CSiftSegEntry>()) as u64,
            ],
            i64::from(nw),
        )?
        .u[0]
            != 0;
        if setup_ok {
            let sh: *mut CLoadShared = unsafe { rd_at(ldr, 24) };
            let relid = tbl_q(Q_REL_OID, rel, ptr::null(), 0) as u32;
            unsafe {
                (*sh).run = *r;
                ptr::write_bytes((&raw mut (*sh).run.common).cast::<u8>(), 0, 44);
                wr_at((&raw mut (*sh).run.common).cast(), 0, relid);
                ptr::copy_nonoverlapping(rows.as_ptr(), sh.add(1).cast::<u8>(), rowsz);
                (*sh).ngroups = ng;
                (*sh).next.store(0, Ordering::Release);
            }
            if f1_stor_a(
                23,
                &[ldr, c"sift_table".as_ptr().cast_mut().cast(), rel],
                &[],
                i64::from(nw),
            )?
            .u[0]
                != 0
            {
                let parts_p: *mut CSiftSegEntry = unsafe { rd_at(ldr, 32) };
                take_shared_groups(sh, parts_p, rel)?;
                let _ = f1_stor_a(25, &[ldr], &[], 0)?;
                unsafe { ptr::copy_nonoverlapping(parts_p, segs.as_mut_ptr(), ng as usize) };
                let _ = f1_stor_a(26, &[ldr], &[], 0)?;
                ran_par = true;
            }
        }
    }
    if !ran_par {
        for g in 0..ng {
            load_write_group_rs(r, rows.as_ptr(), rel, g, &mut segs[g as usize])?;
        }
    }
    Ok(segs)
}

pub(crate) fn ring_stop_drain_rs(
    rl: &mut LoadRingLeader,
    rel: *mut c_void,
) -> Result<Vec<CSiftSegEntry>, SiftError> {
    let rg = rl.rg;
    unsafe { (*rg).closed.store(1, Ordering::Release) };
    let cv = unsafe { (&raw mut (*rg).cv).cast::<c_void>() };
    let _ = f1_xact(21, &[cv], &[], 4)?;
    while let Some((sl, g)) = ring_claim_rs(rg) {
        ring_write_rs(rg, sl, g, rel)?;
    }
    while rl.tail < rl.head {
        let _ = ring_reap_rs(rl, rel, true)?;
    }
    let _ = f1_stor_a(25, &[rl.ldr], &[], 0)?;
    let _ = f1_stor_a(26, &[rl.ldr], &[], 0)?;
    #[cfg(feature = "testing")]
    let _ = f1_xact(29, &[], &[], SIFT_TEST_PHASE_TBL_STOP)?;
    Ok(core::mem::take(&mut rl.segs))
}

pub(crate) fn worker_main_rs(toc: *mut c_void, is_ring: bool) -> Result<(), SiftError> {
    let mut w = [0u8; 72];
    let _ = f1_stor_a(27, &[w.as_mut_ptr().cast(), toc], &[], 0)?;
    let heap: *mut c_void = unsafe { rd_at(w.as_ptr().cast(), 24) };
    let shared: *mut c_void = unsafe { rd_at(w.as_ptr().cast(), 8) };
    let parts: *mut CSiftSegEntry = unsafe { rd_at(w.as_ptr().cast(), 16) };
    let res = (|| -> Result<(), SiftError> {
        if !is_ring {
            take_shared_groups(shared.cast::<CLoadShared>(), parts, heap)?;
        } else {
            let rg = shared.cast::<CLoadRing>();
            let cv = unsafe { (&raw mut (*rg).cv).cast::<c_void>() };
            let we = sift_wait_event(SIFT_WAIT_LOAD_RING as u32);
            loop {
                let _ = f1_xact(21, &[cv], &[], 1)?;
                let claimed = loop {
                    if let Some(hit) = ring_claim_rs(rg) {
                        break Some(hit);
                    }
                    if unsafe { (*rg).closed.load(Ordering::Acquire) } != 0 {
                        break None;
                    }
                    let _ = f1_xact(21, &[cv], &[u64::from(we)], 2)?;
                };
                let _ = f1_xact(21, &[], &[], 3)?;
                let Some((sl, g)) = claimed else {
                    break;
                };
                ring_write_rs(rg, sl, g, heap)?;
            }
        }
        Ok(())
    })();
    let _ = f1_stor_a(28, &[w.as_mut_ptr().cast()], &[], 0);
    res
}
