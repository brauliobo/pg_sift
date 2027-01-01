use crate::leaf::dispatch::*;
use crate::types::{rd_at, wr_at};
use sift_abi::handles::FormDataPgAttribute;
use sift_abi::{HostScan, HostSlot, HostSnap};
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::borrow::PgRef;
pub fn slot_get_all_attrs(slot: &HostSlot, natts: i32) -> Result<SlotInfo, SiftError> {
    let mut io = CSiftF2PgIo { p1: slot.as_ptr().cast(), ..Default::default() };
    pg_call(101, &mut io)?;
    let info = slot_inspect(slot);
    if info.natts != natts as u32 {
        return Err(SiftError::invariant("slot and table descriptors disagree"));
    }
    Ok(info)
}
impl SlotInfo {
    pub(crate) unsafe fn datum(&self, index: usize) -> Option<usize> {
        assert!(index < self.natts as usize);
        unsafe { (!*self.isnull.add(index)).then(|| *self.values.add(index)) }
    }
    pub(crate) unsafe fn set_datum(&self, index: usize, value: Option<usize>) {
        assert!(index < self.natts as usize);
        unsafe {
            self.values.add(index).write(value.unwrap_or_default());
            self.isnull.add(index).write(value.is_none());
        }
    }
}
pub fn slot_set_tid(slot: &HostSlot, tid: u64, table_oid: u32) {
    unsafe {
        wr_at(slot.as_ptr(), pg_layout().slot_tid, sift_abi::ffi::CItemPointerData::from_u64(tid));
        slot.as_ptr().byte_add(pg_layout().slot_table_oid).cast::<u32>().write_unaligned(table_oid);
    }
}
pub fn cur_xid_sub_trigs(rel: Option<&HostRel>) -> Result<(u32, u32, bool), SiftError> {
    let xid = crate::leaf::lock_cur_xid()?;
    let sub = sift_pg_base::pg::xact::current_subxact();
    let mut has_trigs = false;
    if let Some(rel) = rel {
        let mut io = CSiftF2PgIo { p0: rel.as_ptr().cast(), ..Default::default() };
        pg_call(103, &mut io)?;
        has_trigs = io.b0;
    }
    Ok((xid, sub, has_trigs))
}
pub fn pgstat_count_insert(rel: &HostRel, count: u64) -> Result<(), SiftError> {
    pg_call(104, &mut CSiftF2PgIo { p0: rel.as_ptr().cast(), a: 0, u0: count, ..Default::default() })
}
pub fn pgstat_count_delete(rel: &HostRel) -> Result<(), SiftError> {
    pg_call(104, &mut CSiftF2PgIo { p0: rel.as_ptr().cast(), a: 1, ..Default::default() })
}
pub fn pgstat_count_update(rel: &HostRel, hot: bool) -> Result<(), SiftError> {
    pg_call(104, &mut CSiftF2PgIo { p0: rel.as_ptr().cast(), a: 2, b0: hot, ..Default::default() })
}
pub fn vblock_lease_take(rel: &HostRel, want: u64, min_take: u64) -> Result<(u64, u64, bool), SiftError> {
    let mut ctx = VbChunkCtx { rel: rel.as_ptr(), exhausted: false, err: None };
    let mut sub = CSiftF2PgIo {
        p0: rel.as_ptr().cast(),
        p1: (dml_vb_chunk_cb as *mut u8).cast(),
        p2: ptr::from_mut(&mut ctx).cast(),
        u0: want,
        u1: min_take,
        ..Default::default()
    };
    pg_call(105, &mut sub)?;
    if let Some(e) = ctx.err {
        return Err(e);
    }
    Ok((sub.u2, sub.u1, ctx.exhausted))
}
#[derive(Debug)]
pub enum RowChange<'a> {
    Insert(&'a HostSlot),
    Update { old: &'a HostSlot, new: &'a HostSlot },
    Delete(&'a HostSlot),
}
pub fn tbl_log_key(rel: &HostRel, change: RowChange<'_>) -> Result<(), SiftError> {
    use crate::leaf::dml::{SIFT_TBL_ACT_DELETE, SIFT_TBL_ACT_INSERT, SIFT_TBL_ACT_UPDATE};
    let (a, new, old) = match change {
        RowChange::Insert(new) => (SIFT_TBL_ACT_INSERT, new.as_ptr(), ptr::null_mut()),
        RowChange::Update { old, new } => (SIFT_TBL_ACT_UPDATE, new.as_ptr(), old.as_ptr()),
        RowChange::Delete(old) => (SIFT_TBL_ACT_DELETE, ptr::null_mut(), old.as_ptr()),
    };
    let mut io = CSiftF2PgIo { p0: rel.as_ptr().cast(), p1: new.cast(), p2: old.cast(), a, ..Default::default() };
    pg_call(106, &mut io)
}
#[derive(Debug)]
pub struct SingleSlot(core::ptr::NonNull<HostSlot>);
impl core::ops::Deref for SingleSlot {
    type Target = HostSlot;
    fn deref(&self) -> &HostSlot {
        unsafe { self.0.as_ref() }
    }
}
impl Drop for SingleSlot {
    fn drop(&mut self) {
        let _ = c_op_dispatch(11, &mut CSiftF2PgIo { p1: self.as_ptr().cast(), ..Default::default() });
    }
}
pub fn make_single_slot(rel: &HostRel, f2: bool) -> Result<SingleSlot, SiftError> {
    let mut io = CSiftF2PgIo { p0: rel.as_ptr().cast(), b0: f2, ..Default::default() };
    pg_call(107, &mut io)?;
    core::ptr::NonNull::new(io.p1.cast()).map(SingleSlot).ok_or_else(|| SiftError::invariant("missing tuple slot"))
}
pub unsafe fn att_datum_equal(
    rel: &HostRel,
    attnum: u32,
    a: usize,
    a_null: bool,
    b: usize,
    b_null: bool,
) -> Result<bool, SiftError> {
    let mut io = CSiftF2PgIo {
        p0: rel.as_ptr().cast(),
        a: attnum,
        u0: a as u64,
        u1: b as u64,
        b1: a_null,
        b2: b_null,
        ..Default::default()
    };
    pg_call(109, &mut io)?;
    Ok(io.b0)
}
pub unsafe fn cell_of_datum(
    rel: Option<&HostRel>,
    store: &CSiftF2Store,
    slot: Option<&HostSlot>,
    attnum: u32,
    datum: usize,
    out_cell: &mut sift_pg_base::abi::sift_types::CSiftCell,
) -> Result<(), SiftError> {
    let mut io = CSiftF2PgIo {
        p0: rel.map_or(ptr::null_mut(), |r| r.as_ptr()).cast(),
        p1: slot.map_or(ptr::null_mut(), |s| s.as_ptr()).cast(),
        p2: ptr::from_mut(out_cell).cast(),
        cp0: ptr::from_ref(store).cast(),
        a: attnum,
        u0: datum as u64,
        ..Default::default()
    };
    pg_call(110, &mut io)
}
pub fn snap_is_mvcc(snap: &sift_abi::HostSnap) -> bool {
    unsafe { sift_r3_host_snap_is_mvcc(snap.as_ptr()) }
}
pub(crate) unsafe fn scan_shell_alloc<'a>(
    rel: &'a HostRel,
    snap: Option<&sift_abi::HostSnap>,
    flags: u32,
    nkeys: i32,
    key: Option<PgRef<'_, sift_pg_base::sys::pg::ScanKeyData>>,
    parallel: Option<PgRef<'_, CSiftTblF2Parallel>>,
    rs: PgRef<'_, crate::leaf::scan::ScanStateRs>,
) -> Result<(PgRef<'a, HostScan>, &'a HostSnap), SiftError> {
    let mut eb = SiftErrBuf::default();
    let raw =
        unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), pg_layout().size_siftscanshell, 8, true, &mut eb) };
    let shell =
        unsafe { PgRef::from_raw(raw.cast()) }.ok_or_else(|| crate::guard::err_from_buf(SiftStatus::ErrOom, &eb))?;
    let mut sub = CSiftF2PgIo {
        p0: rel.as_ptr().cast(),
        p1: snap.map_or(ptr::null_mut(), |s| s.as_ptr().cast()),
        a: flags,
        ..Default::default()
    };
    pg_call(113, &mut sub)?;
    let sn =
        unsafe { sub.p2.cast::<HostSnap>().as_ref() }.ok_or_else(|| SiftError::invariant("missing scan snapshot"))?;
    let p = raw.cast::<u8>();
    unsafe {
        wr_at(p, pg_layout().scan_rel, rel.as_ptr().cast::<c_void>());
        wr_at(p, pg_layout().scan_snapshot, sn.as_ptr());
        p.add(pg_layout().scan_nkeys).cast::<c_int>().write_unaligned(nkeys);
        wr_at(p, pg_layout().scan_key, key.map_or(ptr::null_mut(), PgRef::as_ptr));
        p.add(pg_layout().scan_rs_flags).cast::<u32>().write_unaligned(flags);
        wr_at(p, pg_layout().scan_rs_parallel, parallel.map_or(ptr::null_mut(), PgRef::as_ptr));
        wr_at(p, pg_layout().f2_scan_ops, &raw const crate::f2::ops_vtable::sift_tbl_v2_ops);
        wr_at(p, pg_layout().f2_scan_rs, rs.as_ptr());
    }
    Ok((shell, sn))
}
pub unsafe fn scan_shell_set_snap(sc: &sift_abi::HostScan, snap: &sift_abi::HostSnap) {
    unsafe { wr_at(sc.as_ptr(), pg_layout().scan_snapshot, snap.as_ptr()) };
}
pub unsafe fn scan_shell_end(sc: &sift_abi::HostScan) -> Result<(), SiftError> {
    pg_call(114, &mut CSiftF2PgIo { p1: sc.as_ptr().cast(), a: 2, ..Default::default() })
}
pub unsafe fn scan_shell_end_bitmap(sc: &sift_abi::HostScan) -> Result<(), SiftError> {
    pg_call(114, &mut CSiftF2PgIo { p1: sc.as_ptr().cast(), a: 3, ..Default::default() })
}
pub fn par_scan_init(rel: &HostRel, pscan: &mut CSiftTblF2Parallel) -> Result<(), SiftError> {
    pscan.nfrozen = 0;
    let mut io = CSiftF2PgIo { p0: rel.as_ptr().cast(), p1: ptr::from_mut(pscan).cast(), a: 0, ..Default::default() };
    pg_call(115, &mut io)?;
    pscan.lock.lock().work = Default::default();
    Ok(())
}
pub fn read_stream_next_block(rs: &sift_abi::HostReadStream) -> Result<u32, SiftError> {
    let mut io = CSiftF2PgIo { p1: rs.as_ptr().cast(), ..Default::default() };
    pg_call(116, &mut io)?;
    Ok(io.a)
}
pub fn host_now_us() -> i64 {
    unsafe { sift_r3_host_now_us() }
}
pub unsafe fn fill_slot_missing_attrs(
    rel: &HostRel,
    store: &CSiftF2Store,
    col_map: Option<&crate::common::CSiftF2ColMap>,
    slot: &HostSlot,
    gm: Option<&crate::types::CSiftColDeltaGranMap>,
    row: u16,
) -> Result<(), SiftError> {
    let Some(map) = col_map.filter(|m| m.has_missing) else {
        return Ok(());
    };
    let slot_p = slot.as_ptr();
    let mut chk = CSiftF2PgIo { p0: rel.as_ptr().cast(), p1: slot_p.cast(), a: 0, ..Default::default() };
    pg_call(118, &mut chk)?;
    if !chk.b0 {
        return Ok(());
    }
    let lim = (chk.b as i32).min(store.natts);
    for a in 1..=lim {
        let lf = unsafe { *store.att_first.add(a as usize) };
        if lf >= 0
            && unsafe { *map.phys_col.add(lf as usize) } < 0
            && unsafe { sift_col_delta_find_row(gm.map_or(ptr::null(), ptr::from_ref), a as i16, row) }.is_null()
        {
            let mut mio = CSiftF2PgIo { p1: slot_p.cast(), a: 1, b: a as u32, ..Default::default() };
            pg_call(118, &mut mio)?;
            if mio.b0 {
                let mut isn = false;
                let _ = unsafe { sift_f2_slot_getattr_single(slot_p.cast(), a, &mut isn) };
                let mut gio = CSiftF2PgIo { p1: slot_p.cast(), a: 2, b: a as u32, ..Default::default() };
                pg_call(118, &mut gio)?;
            }
        }
    }
    Ok(())
}
pub unsafe fn alloc_exact_mcxt<'a>(
    parent: McxtRef<'a>,
    name: &'static core::ffi::CStr,
) -> Result<McxtRef<'a>, SiftError> {
    unsafe {
        sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            sift_r3_host_alloc_exact_cx(parent.as_ptr(), name.as_ptr(), output, eb)
        })?
        .as_ref()
        .ok_or_else(|| SiftError::invariant("missing scan context"))
    }
}
pub unsafe fn gbuf_load_or_open_sliced<'a>(
    rel: &HostRel,
    store: &CSiftF2Store,
    pin: PgRef<'a, crate::types::CSiftF2PartPin>,
    gid: u32,
    sliced: bool,
    mcxt: McxtRef<'_>,
) -> Result<PgRef<'a, crate::types::CSiftF2GranuleBuf>, SiftError> {
    let mut io = CSiftF2PgIo {
        p0: rel.as_ptr().cast(),
        p2: ptr::from_ref(store).cast_mut().cast(),
        p3: pin.as_ptr().cast(),
        p4: mcxt.as_ptr().cast(),
        a: u32::from(sliced),
        b: gid,
        ..Default::default()
    };
    pg_call(120, &mut io)?;
    unsafe { PgRef::from_raw(io.p2.cast()) }.ok_or_else(|| SiftError::invariant("missing scan granule"))
}
pub fn pacer_fg_sample(t0: &mut i64) -> bool {
    unsafe {
        sift_pacer_fg_ops = sift_pacer_fg_ops.wrapping_add(1);
        if (sift_pacer_fg_ops & 15) != 0 {
            false
        } else {
            *t0 = sift_r3_host_now_us();
            true
        }
    }
}
pub fn pacer_fg_record(dt_us: i64) {
    sift_pacer_record_foreground(dt_us);
}
pub unsafe fn struct_epoch_hold(rel: &HostRel, mcxt: McxtRef<'_>) -> bool {
    unsafe { sift_struct_epoch_hold(rel.as_ptr(), mcxt.as_ptr()) }
}
pub fn granule_str_codes(
    gb: &crate::types::CSiftF2GranuleBuf,
    col: i32,
    codes: &mut [u32],
    nulls: &mut [bool],
    dict: &mut sift_pg_base::abi::sift_types::SiftGranuleDict,
) -> Result<bool, SiftError> {
    let n = usize::from(gb.nrows);
    assert!(codes.len() >= n && nulls.len() >= n);
    let mut io = CSiftF2PgIo {
        cp0: ptr::from_ref(gb).cast(),
        p1: codes.as_mut_ptr().cast(),
        p2: nulls.as_mut_ptr().cast(),
        p3: ptr::from_mut(dict).cast(),
        a: 0,
        b: col as u32,
        ..Default::default()
    };
    pg_call(123, &mut io)?;
    Ok(io.b0)
}
pub fn granule_tags_fill(gb: &crate::types::CSiftF2GranuleBuf, col: i32, out: &mut [u8]) {
    assert!(out.len() >= usize::from(gb.nrows));
    unsafe {
        let _ = sift_granule_tags(ptr::from_ref(&gb.view), col, out.as_mut_ptr());
    }
}
pub(crate) unsafe fn dict_pred_prepare<'a>(
    rel: &HostRel,
    part: &'a crate::types::CSiftPart,
    col: i32,
    pred: &crate::types::CColPred,
) -> Result<Option<PgRef<'a, crate::types::CSiftDictPredCache>>, SiftError> {
    let mut dict = CSiftF2PgIo {
        p0: rel.as_ptr().cast(),
        cp0: ptr::from_ref(part).cast(),
        a: 2,
        b: col as u32,
        ..Default::default()
    };
    pg_call(123, &mut dict)?;
    if dict.p1.is_null() {
        return Ok(None);
    }
    let mut io = CSiftF2PgIo { cp0: ptr::from_ref(pred).cast(), cp1: dict.p1, a: 3, ..Default::default() };
    pg_call(123, &mut io)?;
    Ok(unsafe { PgRef::from_raw(io.p2.cast()) })
}
#[derive(Debug, Clone, Copy)]
pub struct SlotInfo {
    pub is_f2: bool,
    pub f2_rs: *mut c_void,
    pub mcxt: *mut sift_abi::HostMemCtx,
    pub values: *mut usize,
    pub isnull: *mut bool,
    pub natts: u32,
    pub nvalid: u32,
    pub table_oid: u32,
    pub has_tid: bool,
    pub tid: u64,
}
pub fn slot_inspect(slot: &HostSlot) -> SlotInfo {
    unsafe {
        let s = slot.as_ptr().cast::<u8>();
        let is_f2 = core::ptr::eq(rd_at::<*const c_void>(s, pg_layout().slot_ops), sift_f2_slot_ops());
        let desc = rd_at::<*const c_void>(s, pg_layout().slot_desc);
        let pos = s.add(pg_layout().slot_pos).cast::<u16>().read_unaligned();
        SlotInfo {
            is_f2,
            f2_rs: if is_f2 { rd_at::<*mut c_void>(s, pg_layout().slot_f2_rs) } else { ptr::null_mut() },
            mcxt: rd_at(s, pg_layout().slot_mcxt),
            values: rd_at(s, pg_layout().slot_values),
            isnull: rd_at(s, pg_layout().slot_isnull),
            natts: sift_pg_base::sys::pg_tupdesc_natts(desc.cast()) as u32,
            nvalid: u32::from(s.add(pg_layout().slot_nvalid).cast::<u16>().read_unaligned()),
            table_oid: s.add(pg_layout().slot_table_oid).cast::<u32>().read_unaligned(),
            has_tid: pos != 0,
            tid: if pos != 0 { slot_pack_tid(slot) } else { 0 },
        }
    }
}
pub fn slot_virtual_clear(slot: &HostSlot) -> Result<(), SiftError> {
    pg_call(202, &mut CSiftF2PgIo { p1: slot.as_ptr().cast(), a: 1, ..Default::default() })
}
pub fn slot_virtual_materialize(slot: &HostSlot) -> Result<(), SiftError> {
    pg_call(202, &mut CSiftF2PgIo { p1: slot.as_ptr().cast(), a: 2, ..Default::default() })
}
pub fn slot_set_nvalid(slot: &HostSlot, nvalid: i16) {
    unsafe { slot.as_ptr().byte_add(pg_layout().slot_nvalid).cast::<i16>().write_unaligned(nvalid) };
}
pub fn slot_mark_nonempty(slot: &HostSlot) {
    unsafe {
        let s = slot.as_ptr().cast::<u8>();
        let fl = s.add(pg_layout().slot_flags).cast::<u16>();
        fl.write_unaligned(fl.read_unaligned() & !(pg_layout().tts_flag_empty as u16));
        s.add(pg_layout().slot_nvalid).cast::<i16>().write_unaligned(0);
    }
}
pub fn slot_store_virtual_tuple(slot: &HostSlot) -> Result<(), SiftError> {
    pg_call(202, &mut CSiftF2PgIo { p1: slot.as_ptr().cast(), a: 5, ..Default::default() })
}
pub fn slot_materialize(slot: &HostSlot) -> Result<(), SiftError> {
    pg_call(202, &mut CSiftF2PgIo { p1: slot.as_ptr().cast(), a: 6, ..Default::default() })
}
pub unsafe fn slot_getattr(slot: &HostSlot, attnum: u32) -> Result<(usize, bool), SiftError> {
    let mut io = CSiftF2PgIo { p1: slot.as_ptr().cast(), a: 7, b: attnum, ..Default::default() };
    pg_call(202, &mut io)?;
    Ok((io.u0 as usize, io.b0))
}
pub fn slot_virtual_getsysattr(slot: &HostSlot, attnum: i32) -> Result<(usize, bool), SiftError> {
    let mut io = CSiftF2PgIo { p1: slot.as_ptr().cast(), a: 8, b: attnum as u32, ..Default::default() };
    pg_call(202, &mut io)?;
    Ok((io.u0 as usize, io.b0))
}
pub unsafe fn slot_attribute(slot: &HostSlot, attnum: u32) -> Result<&FormDataPgAttribute, SiftError> {
    let mut io = CSiftF2PgIo { p2: slot.as_ptr().cast(), a: attnum, b: 9, ..Default::default() };
    pg_call(203, &mut io)?;
    Ok(unsafe { &*io.p1.cast() })
}
fn attribute_length(att: &FormDataPgAttribute) -> i16 {
    unsafe { att.as_ptr().byte_add(pg_layout().att_len).cast::<i16>().read_unaligned() }
}
pub fn datum_from_int(att: &FormDataPgAttribute, val: i64, scale: u8) -> Result<usize, SiftError> {
    let attlen = attribute_length(att);
    if attlen == -1 {
        let mut d = 0u64;
        unsafe { sift_r3_rs_num64_datum(val, scale, &mut d) }?;
        Ok(d as usize)
    } else {
        Ok(sift_abi::datum::from_len(attlen, val))
    }
}
pub fn datum_from_f8(att: &FormDataPgAttribute, val: f64) -> Result<usize, SiftError> {
    let attlen = attribute_length(att);
    if attlen == 4 { Ok(sift_pg_base::pg::float4::datum(val)) } else { Ok(val.to_bits() as usize) }
}
pub unsafe fn datum_from_bytes(
    store: &CSiftF2Store,
    att: &FormDataPgAttribute,
    bytes: &[u8],
    mcxt: McxtRef<'_>,
    borrow_ok: bool,
) -> Result<usize, SiftError> {
    let att = att.as_ptr();
    if store.headerless {
        let mut b_io = CSiftF2PgIo {
            p1: att.cast(),
            cp1: bytes.as_ptr().cast(),
            c: bytes.len() as u32,
            p3: mcxt.as_ptr().cast(),
            b: 2,
            ..Default::default()
        };
        pg_call(203, &mut b_io)?;
        if b_io.b0 {
            return Ok(b_io.u0 as usize);
        }
    }
    let al = match unsafe { *att.cast::<u8>().add(pg_layout().att_align) } {
        b'd' => 8usize,
        b'i' => 4,
        b's' => 2,
        _ => 1,
    };
    if borrow_ok && (bytes.as_ptr() as usize).is_multiple_of(al) {
        Ok(bytes.as_ptr() as usize)
    } else {
        Ok(mcxt.alloc_slice(bytes)?.as_ptr() as usize)
    }
}
pub unsafe fn granule_exc_payload(
    gb: &crate::types::CSiftF2GranuleBuf,
    col: i32,
    row: i32,
) -> Result<Option<&[u8]>, SiftError> {
    let (pay, len) = exc_payload_one(&gb.view, col, row)?;
    Ok((!pay.is_null()).then(|| unsafe { sift_pg_base::guard::opt_slice(pay.cast(), len as usize) }))
}
pub fn numeric_exception(bytes: Option<&[u8]>, mcxt: McxtRef<'_>) -> Result<usize, SiftError> {
    let (pay, len) = bytes.map_or((ptr::null(), 0), |b| (b.as_ptr().cast(), b.len() as u32));
    unsafe {
        sift_pg_base::guard::host_out(0u64, |output, eb| {
            sift_r3_rs_num64_exc_datum(pay, len, mcxt.as_ptr(), output, eb)
        })
        .map(|d| d as usize)
    }
}
pub unsafe fn datum_copy_for_slot(slot: &HostSlot, attnum: u32, datum: usize) -> Result<usize, SiftError> {
    let mut io = CSiftF2PgIo { p2: slot.as_ptr().cast(), a: attnum, b: 4, u0: datum as u64, ..Default::default() };
    pg_call(203, &mut io)?;
    Ok(io.u0 as usize)
}
pub unsafe fn lazy_granule_load(
    rel: &HostRel,
    gb: PgRef<'_, crate::types::CSiftF2GranuleBuf>,
    chunk: u32,
) -> Result<(), SiftError> {
    pg_call(204, &mut CSiftF2PgIo { p0: rel.as_ptr().cast(), p1: gb.as_ptr().cast(), a: chunk, ..Default::default() })
}
#[derive(Debug, Clone, Copy)]
pub struct ActiveSnapState {
    pub snap: *mut sift_abi::HostSnap,
    pub cid: u32,
    pub subxid: u32,
    pub has_own_xid: bool,
    pub serializable: bool,
}
impl ActiveSnapState {
    pub fn empty() -> Self {
        Self { snap: ptr::null_mut(), cid: 0, subxid: 0, has_own_xid: false, serializable: false }
    }
}
pub fn active_snap_state() -> Result<ActiveSnapState, SiftError> {
    let mut io = CSiftF2PgIo::default();
    pg_call(205, &mut io)?;
    Ok(ActiveSnapState {
        snap: io.p1.cast(),
        cid: io.a,
        subxid: sift_pg_base::pg::xact::current_subxact(),
        has_own_xid: sift_pg_base::pg::xact::has_own_xid(),
        serializable: io.b1,
    })
}
#[derive(Debug, Clone, Copy)]
pub struct SnapDetails {
    pub snap_type: u32,
    pub xmin: u32,
    pub xmax: u32,
    pub cid: u32,
    pub xcnt: u32,
    pub xact_compl: u64,
    pub subxcnt: i32,
    pub eff_subxcnt: i32,
    pub suboverflowed: bool,
    pub xip: *mut u32,
    pub subxip: *mut u32,
}
pub fn snap_type_of(snap: &HostSnap) -> c_int {
    unsafe { rd_at(snap.as_ptr(), pg_layout().snap_type) }
}
pub fn snap_curcid_of(snap: &HostSnap) -> u32 {
    unsafe { rd_at(snap.as_ptr(), pg_layout().snap_cid) }
}
pub fn snap_xmin(snap: &HostSnap) -> u32 {
    unsafe { rd_at(snap.as_ptr(), pg_layout().snap_xmin) }
}
pub fn snap_dirty(snap: &HostSnap) -> (u32, u32, u32) {
    unsafe {
        (snap_xmin(snap), rd_at(snap.as_ptr(), pg_layout().snap_xmax), rd_at(snap.as_ptr(), pg_layout().snap_token))
    }
}
pub fn snap_set_dirty(snap: &HostSnap, xmin: u32, xmax: u32, tok: u32) {
    unsafe {
        wr_at(snap.as_ptr(), pg_layout().snap_xmin, xmin);
        wr_at(snap.as_ptr(), pg_layout().snap_xmax, xmax);
        wr_at(snap.as_ptr(), pg_layout().snap_token, tok);
    }
}
pub fn snap_details(snap: &sift_abi::HostSnap, force_mvcc: bool) -> SnapDetails {
    unsafe {
        let p = snap.as_ptr().cast::<u8>();
        let ty = snap_type_of(snap) as u32;
        let mv = force_mvcc || ty == pg_layout().snapshot_mvcc as u32;
        let subovf = rd_at::<bool>(p, pg_layout().snap_overflow);
        let recov = rd_at::<bool>(p, pg_layout().snap_recovery);
        let subxcnt = p.add(pg_layout().snap_subxcnt).cast::<i32>().read_unaligned();
        SnapDetails {
            snap_type: ty,
            xmin: if mv { snap_xmin(snap) } else { 0 },
            xmax: if mv { p.add(pg_layout().snap_xmax).cast::<u32>().read_unaligned() } else { 0 },
            cid: if mv { snap_curcid_of(snap) } else { 0 },
            xcnt: if mv { p.add(pg_layout().snap_xcnt).cast::<u32>().read_unaligned() } else { 0 },
            xact_compl: p.add(pg_layout().snap_xact_compl).cast::<u64>().read_unaligned(),
            subxcnt: if mv { subxcnt } else { 0 },
            eff_subxcnt: if mv { if subovf && !recov { 0 } else { subxcnt.max(0) } } else { 0 },
            suboverflowed: mv && subovf,
            xip: if mv { rd_at::<*mut u32>(p, pg_layout().snap_xip) } else { ptr::null_mut() },
            subxip: if mv { rd_at::<*mut u32>(p, pg_layout().snap_subxip) } else { ptr::null_mut() },
        }
    }
}
pub fn global_vis_test_for(rel: &HostRel) -> Result<PgRef<'_, sift_pg_sys::pg::GlobalVisState>, SiftError> {
    let mut io = CSiftF2PgIo { p0: rel.as_ptr().cast(), a: 2, ..Default::default() };
    pg_call(207, &mut io)?;
    unsafe { PgRef::from_raw(io.p1.cast()) }.ok_or_else(|| SiftError::invariant("missing global visibility state"))
}
pub fn snapshot_any() -> Result<&'static sift_abi::HostSnap, SiftError> {
    let mut io = CSiftF2PgIo { a: 4, ..Default::default() };
    pg_call(207, &mut io)?;
    Ok(unsafe { &*io.p1.cast() })
}
pub fn snapshot_self() -> Result<&'static sift_abi::HostSnap, SiftError> {
    let mut io = CSiftF2PgIo { a: 5, ..Default::default() };
    pg_call(207, &mut io)?;
    Ok(unsafe { &*io.p1.cast() })
}
pub fn with_manifest_publish_shared<T>(
    rel: &HostRel,
    f: impl FnOnce() -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let mut lio = CSiftF2PgIo { p0: rel.as_ptr().cast(), a: 0, ..Default::default() };
    pg_call(219, &mut lio)?;
    let res = f();
    unsafe { sift_manifest_publish_unlock(CSiftManifestPublish { lock: lio.p1.cast(), holdoff: 0, _pad: 0 }) };
    res
}
