//! Live C-ABI FFI bridge for Format 1 scan / fetch / bitmap / sample / analyze /
//! index-delete / index-build state machines (`src/table/f1/{scan_pg,tbl_scan_pg_ext}.c`),
//! backed by `#![forbid(unsafe_code)]` `sift-table-f1::scan_engine`.

#[cfg(feature = "host-pg")]
pub mod exec;
#[cfg(feature = "host-pg")]
pub mod idx;
#[cfg(feature = "host-pg")]
pub mod io;
#[cfg(feature = "host-pg")]
pub mod orch;
#[cfg(feature = "host-pg")]
pub mod reader;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_host::SiftError;
use sift_table_f1::scan_engine::{
    F1AnalyzeRow, F1BlockRowEntry, F1RowVerMeta, F1ScanEngine, F1ScanHost, INVALID_BLOCK_NUMBER,
    SIFT_OFFMASK_WORDS, SIFT_TBL_MAX_OFF, key_from_tid,
};

pub use crate::dml::mvcc::CSiftTblRowVer;
use crate::guard::opt_slice;
pub use sift_abi::ffi::CItemPointerData;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTblBlockRow {
    pub tid: CItemPointerData,
    pub _pad: u16,
    pub token: u32,
    pub pos: u32,
    pub xmin: u32,
    pub cmin: u32,
}

const _: () = assert!(size_of::<CSiftTblBlockRow>() == 24);

pub use sift_pg_table::types::CF1IndexDelItem;

#[derive(Copy, Clone, Debug)]
pub struct CF1ScanIo {
    pub a: u64,
    pub b: u64,
    pub c: u64,
    pub u0: u32,
    pub u1: u32,
    pub u2: u32,
    pub i0: i32,
    pub i1: i32,
    pub b0: bool,
    pub b1: bool,
    pub _pad: [u8; 2],
    pub f0: f64,
    pub p0: *mut c_void,
    pub p1: *mut c_void,
    pub p2: *mut c_void,
    pub rv: CSiftTblRowVer,
    pub mask: [u64; SIFT_OFFMASK_WORDS],
}

impl Default for CF1ScanIo {
    fn default() -> Self {
        Self {
            a: 0,
            b: 0,
            c: 0,
            u0: 0,
            u1: 0,
            u2: 0,
            i0: 0,
            i1: 0,
            b0: false,
            b1: false,
            _pad: [0; 2],
            f0: 0.0,
            p0: ptr::null_mut(),
            p1: ptr::null_mut(),
            p2: ptr::null_mut(),
            rv: CSiftTblRowVer {
                key: 0,
                wbuf: false,
                _pad0: [0; 3],
                xmin: 0,
                cmin: 0,
                flags: 0,
                _pad1: [0; 2],
                token: 0,
                _pad2: 0,
                tuple: ptr::null_mut(),
            },
            mask: [0; SIFT_OFFMASK_WORDS],
        }
    }
}

#[inline]
fn sift_f1_scan_tup_key(tup: *const c_void) -> u64 {
    crate::table::f2::leaf::tbl_q(crate::dml::leaf::Q_F1_TUP_FIELDS, tup, ptr::null(), 0)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(i32)]
pub(crate) enum F1ScanOp {
    VisitNextUnit = 1,
    ParClaim = 2,
    LoadOrdinal = 3,
    OpenGroups = 4,
    GscanSeekEnd = 5,
    GscanStep = 6,
    GscanPlain = 7,
    PageTryRec = 8,
    RowVisible = 9,
    StoreCurrent = 10,
    ClearSlot = 11,
    ResetCursor = 12,
    LoadVblock = 13,
    PageRecVisTup = 14,
    NextVblockLim = 15,
    HotOffsets = 16,
    IsHotMember = 17,
    HotNext = 18,
    ChainSkip = 19,
    FetchRowVis = 20,
    GscanBlockLazy = 21,
    GscanBlockEager = 22,
    FreeTuple = 23,
    StoreTuple = 24,
    StoreLazyRow = 25,
    FetchVisTid = 26,
    SampleNextBlk = 27,
    SampleResetCx = 28,
    SampleNextOff = 29,
    StoreSampleTup = 30,
    AnalyzeStart = 31,
    AnalyzeGrpBlk = 32,
    AnalyzeLoadVb = 33,
    PageRecAnalyze = 34,
    IndexDelCheck = 35,
    LatestTidStep = 36,
    FetchVisStep = 37,
    BuildChainRoot = 38,
    BuildChainEval = 39,
}

#[inline]
fn rv_from_c(c: &CSiftTblRowVer) -> F1RowVerMeta {
    F1RowVerMeta {
        key: c.key,
        wbuf: c.wbuf,
        xmin: c.xmin,
        cmin: c.cmin,
        flags: c.flags,
        token: c.token,
        tup_ptr: c.tuple as usize,
    }
}

#[inline]
fn rv_to_c(r: &F1RowVerMeta) -> CSiftTblRowVer {
    CSiftTblRowVer {
        key: r.key,
        wbuf: r.wbuf,
        _pad0: [0; 3],
        xmin: r.xmin,
        cmin: r.cmin,
        flags: r.flags,
        _pad1: [0; 2],
        token: r.token,
        _pad2: 0,
        tuple: r.tup_ptr as *mut c_void,
    }
}

#[inline]
fn ip_to_key(ip: CItemPointerData) -> u64 {
    key_from_tid(
        (u32::from(ip.bi_hi) << 16) | u32::from(ip.bi_lo),
        ip.ip_posid,
    )
}

pub(crate) fn call_io(ctx: *mut c_void, op: c_int, io: &mut CF1ScanIo) -> Result<(), SiftError> {
    crate::dml::scan::io::scan_io_impl(ctx, op, io)
}

pub(crate) struct PgF1ScanHost {
    pub(crate) scan: *mut c_void,
    pub(crate) slot: *mut sift_abi::HostSlot,
    pub(crate) extra: *mut c_void,
}

impl PgF1ScanHost {
    fn io(&self, op: c_int, mut io: CF1ScanIo) -> Result<CF1ScanIo, SiftError> {
        call_io(self.scan, op, &mut io)?;
        Ok(io)
    }

    fn io0(&self, op: c_int) -> Result<CF1ScanIo, SiftError> {
        self.io(op, CF1ScanIo::default())
    }
}

impl F1ScanHost for PgF1ScanHost {
    type Err = SiftError;

    fn visit_next_unit(&mut self) -> Result<(), Self::Err> {
        self.io0(F1ScanOp::VisitNextUnit as c_int).map(|_| ())
    }

    fn par_claim_unit(&mut self) -> Result<u64, Self::Err> {
        Ok(self.io0(F1ScanOp::ParClaim as c_int)?.a)
    }

    fn load_ordinal(&mut self, ordinal: u32) -> Result<Option<(u32, u32)>, Self::Err> {
        let r = self.io(
            F1ScanOp::LoadOrdinal as c_int,
            CF1ScanIo {
                u0: ordinal,
                ..Default::default()
            },
        )?;
        Ok(r.b0.then_some((r.u1, r.u2)))
    }

    fn open_groups(&mut self, lo: u32, hi: u32) -> Result<bool, Self::Err> {
        Ok(self
            .io(
                F1ScanOp::OpenGroups as c_int,
                CF1ScanIo {
                    u0: lo,
                    u1: hi,
                    ..Default::default()
                },
            )?
            .b0)
    }

    fn gscan_seek_end(&mut self) -> Result<(), Self::Err> {
        self.io0(F1ScanOp::GscanSeekEnd as c_int).map(|_| ())
    }

    fn gscan_step(&mut self, forward: bool) -> Result<Option<F1RowVerMeta>, Self::Err> {
        let r = self.io(
            F1ScanOp::GscanStep as c_int,
            CF1ScanIo {
                b1: forward,
                ..Default::default()
            },
        )?;
        Ok(r.b0.then(|| rv_from_c(&r.rv)))
    }

    fn gscan_plain(&mut self) -> Result<bool, Self::Err> {
        Ok(self.io0(F1ScanOp::GscanPlain as c_int)?.b0)
    }

    fn page_try_rec(&mut self, curv: u32, off: u16) -> Result<Option<F1RowVerMeta>, Self::Err> {
        let r = self.io(
            F1ScanOp::PageTryRec as c_int,
            CF1ScanIo {
                u0: curv,
                u1: u32::from(off),
                ..Default::default()
            },
        )?;
        Ok(r.b0.then(|| rv_from_c(&r.rv)))
    }

    fn row_visible(&mut self, rv: &F1RowVerMeta) -> Result<bool, Self::Err> {
        Ok(self
            .io(
                F1ScanOp::RowVisible as c_int,
                CF1ScanIo {
                    rv: rv_to_c(rv),
                    ..Default::default()
                },
            )?
            .b0)
    }

    fn store_current(&mut self, in_groups: bool, rv: &F1RowVerMeta) -> Result<(), Self::Err> {
        self.io(
            F1ScanOp::StoreCurrent as c_int,
            CF1ScanIo {
                b1: in_groups,
                rv: rv_to_c(rv),
                p0: self.slot.cast(),
                ..Default::default()
            },
        )
        .map(|_| ())
    }

    fn clear_slot(&mut self) -> Result<(), Self::Err> {
        self.io(
            F1ScanOp::ClearSlot as c_int,
            CF1ScanIo {
                p0: self.slot.cast(),
                ..Default::default()
            },
        )
        .map(|_| ())
    }

    fn reset_cursor_pos(&mut self, idx: usize, first: u32) {
        let _ = self.io(
            F1ScanOp::ResetCursor as c_int,
            CF1ScanIo {
                i0: idx as i32,
                u0: first,
                ..Default::default()
            },
        );
    }

    fn load_vblock(&mut self, vblock: u32) -> Result<Option<u64>, Self::Err> {
        let r = self.io(
            F1ScanOp::LoadVblock as c_int,
            CF1ScanIo {
                u0: vblock,
                ..Default::default()
            },
        )?;
        Ok(r.b0.then_some(r.a))
    }

    fn page_rec_visible_tuple(
        &mut self,
        vblock: u32,
        gen_id: u64,
        off: u16,
        chain: bool,
    ) -> Result<Option<usize>, Self::Err> {
        let r = self.io(
            F1ScanOp::PageRecVisTup as c_int,
            CF1ScanIo {
                a: gen_id,
                u0: vblock,
                u1: u32::from(off),
                b1: chain,
                ..Default::default()
            },
        )?;
        Ok((!r.p0.is_null()).then_some(r.p0 as usize))
    }

    fn next_vblock_limit(&mut self) -> Result<u64, Self::Err> {
        Ok(self.io0(F1ScanOp::NextVblockLim as c_int)?.a)
    }

    fn hot_offsets(&mut self, vblock: u32) -> Result<[u64; SIFT_OFFMASK_WORDS], Self::Err> {
        Ok(self
            .io(
                F1ScanOp::HotOffsets as c_int,
                CF1ScanIo {
                    u0: vblock,
                    ..Default::default()
                },
            )?
            .mask)
    }

    fn is_hot_member(&mut self, key: u64) -> Result<bool, Self::Err> {
        Ok(self
            .io(
                F1ScanOp::IsHotMember as c_int,
                CF1ScanIo {
                    a: key,
                    ..Default::default()
                },
            )?
            .b0)
    }

    fn hot_next(&mut self, key: u64) -> Result<Option<u64>, Self::Err> {
        let r = self.io(
            F1ScanOp::HotNext as c_int,
            CF1ScanIo {
                a: key,
                ..Default::default()
            },
        )?;
        Ok(r.b0.then_some(r.b))
    }

    fn chain_skip(&mut self, key: u64) -> Result<u64, Self::Err> {
        Ok(self
            .io(
                F1ScanOp::ChainSkip as c_int,
                CF1ScanIo {
                    a: key,
                    ..Default::default()
                },
            )?
            .b)
    }

    fn fetch_row_visible(&mut self, key: u64) -> Result<Option<usize>, Self::Err> {
        let r = self.io(
            F1ScanOp::FetchRowVis as c_int,
            CF1ScanIo {
                a: key,
                ..Default::default()
            },
        )?;
        Ok((!r.p0.is_null()).then_some(r.p0 as usize))
    }

    fn gscan_block_lazy(
        &mut self,
        vblock: u32,
        mask: Option<&[u64; SIFT_OFFMASK_WORDS]>,
    ) -> Result<Vec<F1BlockRowEntry>, Self::Err> {
        let mut buf = [CSiftTblBlockRow::default(); SIFT_TBL_MAX_OFF as usize];
        let r = self.io(
            F1ScanOp::GscanBlockLazy as c_int,
            CF1ScanIo {
                u0: vblock,
                b1: mask.is_some(),
                p0: buf.as_mut_ptr().cast::<c_void>(),
                mask: mask.copied().unwrap_or([0; SIFT_OFFMASK_WORDS]),
                ..Default::default()
            },
        )?;
        let n = r.i0.max(0) as usize;
        Ok(buf[..n]
            .iter()
            .map(|e| F1BlockRowEntry {
                key: ip_to_key(e.tid),
                token: e.token,
                pos: e.pos,
                xmin: e.xmin,
                cmin: e.cmin,
            })
            .collect())
    }

    fn gscan_block_eager(
        &mut self,
        vblock: u32,
        mask: Option<&[u64; SIFT_OFFMASK_WORDS]>,
    ) -> Result<Vec<(F1RowVerMeta, usize)>, Self::Err> {
        let mut tups = [ptr::null_mut::<c_void>(); SIFT_TBL_MAX_OFF as usize];
        let mut xmins = [0u32; SIFT_TBL_MAX_OFF as usize];
        let mut cmins = [0u32; SIFT_TBL_MAX_OFF as usize];
        let r = self.io(
            F1ScanOp::GscanBlockEager as c_int,
            CF1ScanIo {
                u0: vblock,
                b1: mask.is_some(),
                p0: tups.as_mut_ptr().cast::<c_void>(),
                p1: xmins.as_mut_ptr().cast::<c_void>(),
                p2: cmins.as_mut_ptr().cast::<c_void>(),
                mask: mask.copied().unwrap_or([0; SIFT_OFFMASK_WORDS]),
                ..Default::default()
            },
        )?;
        let n = r.i0.max(0) as usize;
        Ok((0..n)
            .map(|i| {
                // SAFETY: `tups[i]` is a valid `HeapTuple` returned by `sift_tbl_gscan_block`.
                let key = sift_f1_scan_tup_key(tups[i]);
                (
                    F1RowVerMeta {
                        key,
                        wbuf: false,
                        xmin: xmins[i],
                        cmin: cmins[i],
                        flags: 0,
                        token: 0,
                        tup_ptr: tups[i] as usize,
                    },
                    tups[i] as usize,
                )
            })
            .collect())
    }

    fn free_tuple(&mut self, tup_ptr: usize) {
        let _ = self.io(
            F1ScanOp::FreeTuple as c_int,
            CF1ScanIo {
                p0: tup_ptr as *mut c_void,
                ..Default::default()
            },
        );
    }

    fn store_tuple(&mut self, tup_ptr: usize) -> Result<(), Self::Err> {
        self.io(
            F1ScanOp::StoreTuple as c_int,
            CF1ScanIo {
                p0: self.slot.cast(),
                p1: tup_ptr as *mut c_void,
                ..Default::default()
            },
        )
        .map(|_| ())
    }

    fn store_lazy_block_row(&mut self, row: &F1BlockRowEntry) -> Result<bool, Self::Err> {
        Ok(self
            .io(
                F1ScanOp::StoreLazyRow as c_int,
                CF1ScanIo {
                    a: row.key,
                    u0: row.token,
                    u1: row.pos,
                    p0: self.slot.cast(),
                    ..Default::default()
                },
            )?
            .b0)
    }

    fn fetch_visible_tid(&mut self, key: u64, no_visible: bool) -> Result<bool, Self::Err> {
        Ok(self
            .io(
                F1ScanOp::FetchVisTid as c_int,
                CF1ScanIo {
                    a: key,
                    b1: no_visible,
                    p0: self.slot.cast(),
                    ..Default::default()
                },
            )?
            .b0)
    }

    fn sample_next_blk(&mut self, cur_blk: u32) -> Result<Option<u32>, Self::Err> {
        let r = self.io(
            F1ScanOp::SampleNextBlk as c_int,
            CF1ScanIo {
                u0: cur_blk,
                p0: self.extra,
                ..Default::default()
            },
        )?;
        Ok((r.u1 != INVALID_BLOCK_NUMBER).then_some(r.u1))
    }

    fn sample_reset_rowcxt(&mut self) -> Result<(), Self::Err> {
        self.io0(F1ScanOp::SampleResetCx as c_int).map(|_| ())
    }

    fn sample_next_off(&mut self, blk: u32, max_off: u16) -> Result<Option<u16>, Self::Err> {
        let r = self.io(
            F1ScanOp::SampleNextOff as c_int,
            CF1ScanIo {
                u0: blk,
                u1: u32::from(max_off),
                p0: self.extra,
                ..Default::default()
            },
        )?;
        Ok((r.u2 != 0).then_some(r.u2 as u16))
    }

    fn store_sample_tuple(&mut self, tup_ptr: usize) -> Result<(), Self::Err> {
        self.io(
            F1ScanOp::StoreSampleTup as c_int,
            CF1ScanIo {
                p0: self.slot.cast(),
                p1: tup_ptr as *mut c_void,
                ..Default::default()
            },
        )
        .map(|_| ())
    }

    fn check_interrupts(&mut self) -> Result<(), Self::Err> {
        crate::pg::check_interrupts()
    }

    fn analyze_start(&mut self) -> Result<(u64, u64, u64, u32), Self::Err> {
        let r = self.io0(F1ScanOp::AnalyzeStart as c_int)?;
        Ok((r.a, r.b, r.c, r.u0))
    }

    fn analyze_group_block(&mut self, c: u64) -> Result<(u64, u64, f64), Self::Err> {
        let r = self.io(
            F1ScanOp::AnalyzeGrpBlk as c_int,
            CF1ScanIo {
                a: c,
                ..Default::default()
            },
        )?;
        Ok((r.a, r.b, r.f0))
    }

    fn analyze_load_vblock(&mut self, cur: u64) -> Result<Vec<F1AnalyzeRow>, Self::Err> {
        let mut tups = [ptr::null_mut::<c_void>(); SIFT_TBL_MAX_OFF as usize];
        let mut xmins = [0u32; SIFT_TBL_MAX_OFF as usize];
        let mut cmins = [0u32; SIFT_TBL_MAX_OFF as usize];
        let r = self.io(
            F1ScanOp::AnalyzeLoadVb as c_int,
            CF1ScanIo {
                a: cur,
                p0: tups.as_mut_ptr().cast::<c_void>(),
                p1: xmins.as_mut_ptr().cast::<c_void>(),
                p2: cmins.as_mut_ptr().cast::<c_void>(),
                ..Default::default()
            },
        )?;
        let n = r.i0.max(0) as usize;
        Ok((0..n)
            .map(|i| {
                // SAFETY: `tups[i]` is a valid `HeapTuple`.
                let key = sift_f1_scan_tup_key(tups[i]);
                F1AnalyzeRow {
                    tup_ptr: tups[i] as usize,
                    key,
                    xmin: xmins[i],
                    cmin: cmins[i],
                }
            })
            .collect())
    }

    fn page_rec_analyze_tuple(
        &mut self,
        curv: u32,
        off: u16,
    ) -> Result<Option<Option<usize>>, Self::Err> {
        let r = self.io(
            F1ScanOp::PageRecAnalyze as c_int,
            CF1ScanIo {
                u0: curv,
                u1: u32::from(off),
                ..Default::default()
            },
        )?;
        Ok(r.b0.then(|| (!r.p0.is_null()).then_some(r.p0 as usize)))
    }

    fn analyze_row_visible(&mut self, row: &F1AnalyzeRow) -> Result<bool, Self::Err> {
        Ok(self
            .io(
                F1ScanOp::RowVisible as c_int,
                CF1ScanIo {
                    rv: rv_to_c(&F1RowVerMeta {
                        key: row.key,
                        wbuf: false,
                        xmin: row.xmin,
                        cmin: row.cmin,
                        flags: 0,
                        token: 0,
                        tup_ptr: row.tup_ptr,
                    }),
                    b1: true,
                    ..Default::default()
                },
            )?
            .b0)
    }
}

pub(crate) fn sift_rs_f1_scan_new() -> *mut c_void {
    Box::into_raw(Box::new(F1ScanEngine::default())).cast::<c_void>()
}

/// # Safety
/// `rs` must be null or returned by `sift_rs_f1_scan_new`.
pub(crate) unsafe fn sift_rs_f1_scan_free(rs: *mut c_void) {
    if !rs.is_null() {
        // SAFETY: allocated via `Box::into_raw`.
        let _ = unsafe { Box::from_raw(rs.cast::<F1ScanEngine>()) };
    }
}

/// # Safety
/// `rs` must be valid.
pub(crate) unsafe fn sift_rs_f1_scan_open_state(
    rs: *mut c_void,
    nseg: c_int,
    ndpages: u32,
    is_par: bool,
    par_nunits: u64,
    par_nwbuf: u64,
) {
    if !rs.is_null() {
        // SAFETY: `rs` is a valid `F1ScanEngine`.
        unsafe { &mut *rs.cast::<F1ScanEngine>() }.open_state(
            nseg.max(0) as usize,
            ndpages,
            is_par,
            par_nunits,
            par_nwbuf,
        );
    }
}

/// # Safety
/// `rs` must be valid.
pub(crate) unsafe fn sift_rs_f1_scan_close_state(
    rs: *mut c_void,
    rescan: bool,
    reversals_out: &mut u64,
) {
    if rs.is_null() {
        return;
    }
    // SAFETY: `rs` is a valid `F1ScanEngine`.
    let eng = unsafe { &mut *rs.cast::<F1ScanEngine>() };
    *reversals_out = eng.reversals;
    if rescan {
        eng.rescan_reset();
    } else {
        eng.close_state();
    }
}

/// # Safety
/// `rs` must be valid.
pub(crate) unsafe fn sift_rs_f1_scan_set_tidrange(rs: *mut c_void, min_key: u64, max_key: u64) {
    if !rs.is_null() {
        // SAFETY: `rs` is a valid `F1ScanEngine`.
        unsafe { &mut *rs.cast::<F1ScanEngine>() }.set_tidrange(min_key, max_key);
    }
}

/// # Safety
/// `rs` must be valid.
pub(crate) unsafe fn sift_rs_f1_scan_in_groups(rs: *const c_void) -> bool {
    if rs.is_null() {
        return false;
    }
    // SAFETY: `rs` is a valid `F1ScanEngine`.
    unsafe { &*rs.cast::<F1ScanEngine>() }.in_groups
}

/// # Safety
/// `rs` must be valid.
pub(crate) unsafe fn sift_rs_f1_scan_in_range(rs: *const c_void, blk: u32) -> bool {
    if rs.is_null() {
        return true;
    }
    // SAFETY: `rs` is a valid `F1ScanEngine`.
    let eng = unsafe { &*rs.cast::<F1ScanEngine>() };
    !eng.has_range || (blk >= (eng.min_key >> 16) as u32 && blk <= (eng.max_key >> 16) as u32)
}

/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f1_scan_next_ver(
    rs: *mut c_void,
    scan: *mut c_void,
    rv_out: *mut CSiftTblRowVer,
    found_out: &mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let eng = &mut *rs.cast::<F1ScanEngine>();
        let mut host = PgF1ScanHost {
            scan,
            slot: ptr::null_mut(),
            extra: ptr::null_mut(),
        };
        let res = eng.next_version(&mut host)?;
        if let Some(rv) = res {
            *rv_out = rv_to_c(&rv);
            *found_out = true;
        } else {
            *found_out = false;
        }
        Ok(())
    }
}

/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f1_scan_getnextslot(
    rs: *mut c_void,
    scan: *mut c_void,
    slot: *mut sift_abi::HostSlot,
    fwd: bool,
    found_out: &mut bool,
) -> Result<(), SiftError> {
    // SAFETY: `rs` is a valid `F1ScanEngine`.
    let eng = unsafe { &mut *rs.cast::<F1ScanEngine>() };
    let mut host = PgF1ScanHost {
        scan,
        slot,
        extra: ptr::null_mut(),
    };
    let found = eng.getnextslot(&mut host, fwd)?;
    *found_out = found;
    Ok(())
}

/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_scan_bitmap_page(
    rs: *mut c_void,
    scan: *mut c_void,
    vblock: u32,
    offsets: *const u16,
    n: c_int,
    chain: bool,
    bulk_rows: u32,
    no_visible: bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `rs` is a valid `F1ScanEngine`.
    let eng = unsafe { &mut *rs.cast::<F1ScanEngine>() };
    let offs = if n < 0 {
        None
    } else {
        // SAFETY: caller provides `n` readable `OffsetNumber`s.
        Some(unsafe { opt_slice(offsets, n as usize) })
    };
    let mut host = PgF1ScanHost {
        scan,
        slot: ptr::null_mut(),
        extra: ptr::null_mut(),
    };
    eng.bitmap_page(&mut host, vblock, offs, chain, bulk_rows, no_visible)
}

/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f1_scan_bitmap_emit(
    rs: *mut c_void,
    scan: *mut c_void,
    slot: *mut sift_abi::HostSlot,
    no_visible: bool,
    found_out: &mut bool,
) -> Result<(), SiftError> {
    // SAFETY: `rs` is a valid `F1ScanEngine`.
    let eng = unsafe { &mut *rs.cast::<F1ScanEngine>() };
    let mut host = PgF1ScanHost {
        scan,
        slot,
        extra: ptr::null_mut(),
    };
    let found = eng.bitmap_emit(&mut host, no_visible)?;
    *found_out = found;
    Ok(())
}

/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f1_scan_sample_blk(
    rs: *mut c_void,
    scan: *mut c_void,
    scanstate: *mut c_void,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `rs` is a valid `F1ScanEngine`.
    let eng = unsafe { &mut *rs.cast::<F1ScanEngine>() };
    let mut host = PgF1ScanHost {
        scan,
        slot: ptr::null_mut(),
        extra: scanstate,
    };
    let found = eng.sample_next_block(&mut host)?;
    // SAFETY: caller provides writable `found_out`.
    unsafe { *found_out = found };
    Ok(())
}

/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f1_scan_sample_tup(
    rs: *mut c_void,
    scan: *mut c_void,
    scanstate: *mut c_void,
    slot: *mut sift_abi::HostSlot,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `rs` is a valid `F1ScanEngine`.
    let eng = unsafe { &mut *rs.cast::<F1ScanEngine>() };
    let mut host = PgF1ScanHost {
        scan,
        slot,
        extra: scanstate,
    };
    let found = eng.sample_next_tuple(&mut host)?;
    // SAFETY: caller provides writable `found_out`.
    unsafe { *found_out = found };
    Ok(())
}
