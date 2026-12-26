//! SQL test harnesses for `check` (`sift_test_check_flip`, `sift_test_check_legacy_delvec`,
//! `sift_test_check_rewrite`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;
use core::slice;

use sift_abi::SiftErrBuf;
use sift_abi::format::{SIFT_PAGE_PAYLOAD, SIFT_PART_FLAG_INLINE_STREAM};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_wire::page::crc32c;
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;

use crate::f2c_preagg_derived_ffi::derived_abi::SiftDerivedLedger;
use crate::f2d_storage_ffi::abi::{
    CSecDirEntry, SIFT_SEC_FLAG_COMPRESSED, SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_NO_CRC,
    SIFT_SEC_FLAG_REQUIRED, pg_free,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftPart, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2d_storage_ffi::granule_abi::{CChunkRef, CGranuleHeader, CGranuleView, SIFT_ENC_MASK};
use crate::f2d_storage_ffi::granule_core_ffi::{
    sift_rs_granule_open_part, sift_rs_granule_visit_wide,
};
use crate::f2d_storage_ffi::test_sql::common::{
    col_meta_read, manifest_new_gen, part_l0_head_rs, part_open_desc_rs, part_open_rs,
    part_read_granule_rs, part_section_rs, part_write_rs, read_all_partitions, read_parts_vec,
};
use crate::f2d_storage_ffi::test_sql::core::CScopeRef;
use crate::f2d_storage_ffi::test_sql::host::{
    BUF_LOCK_EXCL, BufPin, F2tCall, LOCK_NO, LOCK_ROW_EXCL, RelGuard, SqlRet, arg_bool, arg_i32,
    check_st, err_msg, host_call,
};
use crate::r3_f2_gp_ffi::delvec_ffi::CDvHeaderData;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_page_block;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::{CPartIn, CSecInput};
use crate::r3_f2_gp_ffi::l0_ffi::shard_dir::sift_l0_page_is_dir;

#[allow(unused_imports)]
use crate::abi::consts::SEC_GRANULES;
#[allow(unused_imports)]
use crate::f2::consts::SEC_DELVEC;
#[allow(unused_imports)]
use crate::f2::consts::SEC_SCOPE_HDR;
#[allow(unused_imports)]
use crate::f2::consts::SEC_SCOPE_ROOT;

const F2T_SCOPEREF_HELD: u8 = 1 | 2 | 4;
const F2T_L0_DIR_HEAPREF: u16 = 1 << 0;
const F2T_L0_SLAB_HEAPREF: u16 = 1 << 3;
const F2T_DVG_KIND_MASK: u16 = 0x0F;
const F2T_DV_ARRAY16: u16 = 1;

#[repr(C)]
struct CPackedSlotHead {
    off: u16,
    _len: u16,
}

#[repr(C)]
struct CPackedPageHead {
    _magic: u32,
    _version: u16,
    _nslots: u16,
    _crc32c: u32,
    _used_end: u16,
    _reserved: u16,
    slots: [CPackedSlotHead; 32],
}

#[repr(C)]
struct CDvGranEntry {
    granule_id: u32,
    kind: u16,
    ndead: u16,
    payload_off: u32,
    xmax_off: u32,
    xid_max: u64,
}

#[repr(C)]
struct CTblBlobRefHead {
    _magic: u32,
    _raw_len: u32,
    _stored_len: u32,
    _crc32c: u32,
    _flags: u16,
    nextents: u16,
    _pad: u32,
    _gen: u64,
    ext0_start: u32,
}

pub(super) fn am_is_derived(am: u16) -> bool {
    matches!(am, 4 | 5 | 6)
}

pub(super) fn derived_part_id(rel: *mut c_void) -> Result<u32, SiftError> {
    let mut c = F2tCall::default();
    c.p[0] = rel;
    host_call(152, &mut c)?;
    Ok(c.u[0] as u32)
}

pub(super) fn first_part(
    rel: *mut c_void,
) -> Result<(CSiftPartitionEntry, CSiftPartDesc, *mut CSiftPart), SiftError> {
    let (_, entries) = read_all_partitions(rel)?;
    for e in entries {
        let parts = read_parts_vec(rel, &e)?;
        if let Some(&pd) = parts.first() {
            let p = part_open_desc_rs(rel, &pd, e.part_id as u32)?;
            return Ok((e, pd, p));
        }
    }
    Err(err_msg("the relation has no part"))
}

fn flip_stream(rel: *mut c_void, part: *const CSiftPart, off: u64) -> Result<(), SiftError> {
    // SAFETY: `part` is a valid opened `CSiftPart`.
    let (is_packed, flags) = unsafe { ((*part).is_packed, (*part).hdr.flags) };
    if is_packed || (flags & SIFT_PART_FLAG_INLINE_STREAM) != 0 {
        return Err(err_msg(
            "the part keeps its stream in its header page: give the table more rows",
        ));
    }
    let page_no = off / (SIFT_PAGE_PAYLOAD as u64);
    let page_off = (off % (SIFT_PAGE_PAYLOAD as u64)) as usize;
    // SAFETY: `sift_part_page_block` is non-throwing Rust.
    let blk = unsafe { sift_part_page_block(part.cast(), page_no) };
    let pin = BufPin::read(rel, 0, blk, BUF_LOCK_EXCL)?;
    // SAFETY: `page_off < SIFT_PAGE_PAYLOAD`.
    unsafe { *pin.data.add(page_off) ^= 0x55 };
    pin.finish(true, false, None, false)
}

fn flip_chunk(
    rel: *mut c_void,
    part: *const CSiftPart,
    col: i32,
    off: u32,
) -> Result<String, SiftError> {
    let (rec, gd) = part_read_granule_rs(rel, part, 0)?;
    // SAFETY: chunk[col + 1] follows `CGranuleHeader`.
    let cref = unsafe {
        ptr::read_unaligned(
            rec.cast::<u8>()
                .add(size_of::<CGranuleHeader>() + ((col + 1) as usize) * size_of::<CChunkRef>())
                .cast::<CChunkRef>(),
        )
    };
    // SAFETY: free granule record buffer.
    unsafe { pg_free(rec.cast()) };
    if off >= cref.len {
        return Err(err_msg(format!("the chunk holds {} bytes", cref.len)));
    }
    let Some(gs) = part_section_rs(part, SEC_GRANULES) else {
        return Err(err_msg("missing SEC_GRANULES"));
    };
    flip_stream(
        rel,
        part,
        gs.off + gd.data_off + u64::from(cref.off) + u64::from(off),
    )?;
    Ok(format!("encoding {}", cref.enc & SIFT_ENC_MASK))
}

fn slab_heapref(rel: *mut c_void) -> Result<(), SiftError> {
    let (_, entries) = read_all_partitions(rel)?;
    for e in &entries {
        let h = part_l0_head_rs(rel, e)?;
        if h != INVALID_BLOCK_NUMBER {
            let pin = BufPin::read(rel, 0, h, BUF_LOCK_EXCL)?;
            // SAFETY: `sift_l0_page_is_dir` is pure Rust; `SIFT_L0_DIR(pg)->dir_flags` is at +46
            // (`sizeof(SiftL0SlabPageData)=40` + `offsetof(SiftL0ShardDirData, dir_flags)=6`),
            // and `SIFT_L0_SL(pg)->flags` is at +4.
            unsafe {
                if sift_l0_page_is_dir(pin.page.cast::<c_char>()) {
                    *pin.data.add(46).cast::<u16>() |= F2T_L0_DIR_HEAPREF;
                } else {
                    *pin.data.add(4).cast::<u16>() |= F2T_L0_SLAB_HEAPREF;
                }
            }
            return pin.finish(true, false, None, false);
        }
    }
    Err(err_msg("the relation has no micro-slab"))
}

pub(super) fn derived_ledger_read_rs(rel: *mut c_void) -> Result<SiftDerivedLedger, SiftError> {
    let meta = col_meta_read(rel)?;
    if !am_is_derived(meta.common.am_kind) {
        return Err(err_msg("the relation is not a derived index"));
    }
    // SAFETY: `SiftDerivedLedger` is POD.
    let mut ledger: SiftDerivedLedger = unsafe { zeroed() };
    let mut c = F2tCall::default();
    c.p[0] = rel;
    c.p[1] = (&raw const meta).cast_mut().cast();
    c.p[2] = (&raw mut ledger).cast();
    host_call(150, &mut c)?;
    Ok(ledger)
}

fn first_derived_part(rel: *mut c_void, want_delvec: bool) -> Result<*mut CSiftPart, SiftError> {
    let ledger = derived_ledger_read_rs(rel)?;
    let pid = derived_part_id(rel)?;
    for i in 0..ledger.n as usize {
        // SAFETY: `ledger.records` has `ledger.n` entries.
        let rec = unsafe { &*ledger.records.add(i) };
        if rec.part.part_gen == 0 {
            continue;
        }
        let part = part_open_rs(rel, rec.part.header_blk, rec.part.part_gen, pid)?;
        if !want_delvec || part_section_rs(part, SEC_DELVEC).is_some() {
            return Ok(part);
        }
    }
    Err(err_msg(if want_delvec {
        "the relation has no deletion vector"
    } else {
        "the relation has no derived part"
    }))
}

fn first_scope_part(rel: *mut c_void) -> Result<*mut CSiftPart, SiftError> {
    let meta = col_meta_read(rel)?;
    let mut c = F2tCall::default();
    c.p[0] = rel;
    c.p[1] = (&raw const meta).cast_mut().cast();
    host_call(49, &mut c)?;
    let n = c.u[0] as usize;
    if n > 0 && !c.p[2].is_null() {
        // SAFETY: `sift_manifest_read_scopes` returned `n` valid `CScopeRef`s.
        let refs = unsafe { slice::from_raw_parts(c.p[2].cast::<CScopeRef>(), n) };
        for r in refs {
            if (r.flags & F2T_SCOPEREF_HELD) != 0 && r.header_blk != INVALID_BLOCK_NUMBER {
                return part_open_rs(rel, r.header_blk, r.meta_gen, 0);
            }
        }
    }
    Err(err_msg("the relation has no scope summary"))
}

unsafe extern "C" fn first_wide_block_cb(
    _v: *const CGranuleView,
    _col: c_int,
    _row: u16,
    bytes: *const c_char,
    _len: u32,
    arg: *mut c_void,
) -> bool {
    if bytes.is_null() {
        return false;
    }
    // SAFETY: `bytes` points to `SiftTblBlobRef` header; `arg` points to `u32`.
    unsafe {
        let r = ptr::read_unaligned(bytes.cast::<CTblBlobRefHead>());
        if r.nextents > 0 {
            *arg.cast::<u32>() = r.ext0_start;
            return true;
        }
    }
    false
}

fn first_wide_block(part: *const CSiftPart, rel: *mut c_void) -> Result<u32, SiftError> {
    let (rec, gd) = part_read_granule_rs(rel, part, 0)?;
    // SAFETY: `CGranuleView` is POD.
    let mut v: CGranuleView = unsafe { zeroed() };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_granule_open_part` returns `SiftStatus`.
    check_st(
        unsafe {
            sift_rs_granule_open_part(rel, part.cast(), rec, gd.data_len, &gd, &mut v, &mut eb)
        },
        &eb,
    )?;
    // SAFETY: `v.hdr` is valid.
    let nchunks = unsafe { i32::from((*v.hdr).nchunks) };
    let mut blk = INVALID_BLOCK_NUMBER;
    let mut stopped = false;
    // SAFETY: `sift_rs_granule_visit_wide` returns `SiftStatus`.
    check_st(
        unsafe {
            sift_rs_granule_visit_wide(
                &v,
                0,
                nchunks - 1,
                ptr::null(),
                0,
                c_int::from(gd.nrows),
                first_wide_block_cb,
                (&raw mut blk).cast(),
                &mut stopped,
                &mut eb,
            )
        },
        &eb,
    )?;
    if stopped {
        Ok(blk)
    } else {
        Err(err_msg(
            "the first granule holds no wide value in an extent",
        ))
    }
}

pub fn sql_check_flip(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let target = arg_i32(fcinfo, 1)?;
    let col = arg_i32(fcinfo, 2)?;
    let off = arg_i32(fcinfo, 3)?;
    let what = match target {
        0 => {
            let (_, _, p) = first_part(rel.raw())?;
            flip_chunk(rel.raw(), p, col, off as u32)?
        }
        1 => {
            let p = first_derived_part(rel.raw(), false)?;
            flip_chunk(rel.raw(), p, col, off as u32)?
        }
        2 => {
            let p = first_scope_part(rel.raw())?;
            let sec = part_section_rs(p, SEC_SCOPE_HDR)
                .or_else(|| part_section_rs(p, SEC_SCOPE_ROOT))
                .ok_or_else(|| err_msg("missing scope section"))?;
            flip_stream(rel.raw(), p, sec.off + off as u64)?;
            "ok".to_owned()
        }
        3 => {
            let (_, _, p) = first_part(rel.raw())?;
            let blk = first_wide_block(p, rel.raw())?;
            let pin = BufPin::read(rel.raw(), 0, blk, BUF_LOCK_EXCL)?;
            // SAFETY: `off` is within the page payload.
            unsafe { *pin.data.add(off as usize) ^= 0x55 };
            pin.finish(true, false, None, false)?;
            "ok".to_owned()
        }
        4 => {
            slab_heapref(rel.raw())?;
            "ok".to_owned()
        }
        _ => return Err(err_msg("no such target")),
    };
    SqlRet::text(&what)
}

pub fn sql_check_legacy_delvec(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let first_row = arg_i32(fcinfo, 1)?;
    let keep = arg_bool(fcinfo, 2)?;
    let part = first_derived_part(rel.raw(), true)?;
    // SAFETY: `part` is valid.
    let (nsec, secdir, header_blk, is_packed, pack_slot, secdir_off) = unsafe {
        (
            (*part).hdr.nsec as usize,
            (*part).secdir,
            (*part).header_blk,
            (*part).is_packed,
            (*part).pack_slot as usize,
            (*part).hdr.secdir_off as usize,
        )
    };
    // SAFETY: `secdir` has `nsec` entries.
    let sec_idx = unsafe { slice::from_raw_parts(secdir, nsec) }
        .iter()
        .position(|s| s.tag == SEC_DELVEC)
        .ok_or_else(|| err_msg("missing SEC_DELVEC"))?;
    // SAFETY: `sec_idx < nsec`.
    let sec = unsafe { *secdir.add(sec_idx) };
    if (sec.flags & SIFT_SEC_FLAG_COMPRESSED) != 0 {
        return Err(err_msg("the test requires an uncompressed deletion vector"));
    }
    let hpin = BufPin::read(rel.raw(), 0, header_blk, BUF_LOCK_EXCL)?;
    // SAFETY: compute part image start inside header page payload (packed or regular).
    let image = unsafe {
        let mut d = hpin.data;
        if is_packed {
            let slot_off = (*d.cast::<CPackedPageHead>()).slots[pack_slot].off as usize;
            d = d.add(slot_off);
        }
        d
    };
    // SAFETY: `entry` points to the on-page `SiftSecDirEntry` for `SEC_DELVEC`.
    let entry = unsafe { &mut *image.add(secdir_off).cast::<CSecDirEntry>().add(sec_idx) };
    let (dpin, base): (Option<BufPin>, *mut u8) = if (entry.flags & SIFT_SEC_FLAG_INLINE) != 0 {
        // SAFETY: inline section lies within `image`.
        (None, unsafe { image.add(entry.off as usize) })
    } else {
        let poff = (entry.off % (SIFT_PAGE_PAYLOAD as u64)) as usize;
        if poff + (entry.len as usize) > SIFT_PAGE_PAYLOAD {
            return Err(err_msg("the deletion vector spans a page"));
        }
        // SAFETY: `sift_part_page_block` is non-throwing Rust.
        let blk =
            unsafe { sift_part_page_block(part.cast(), entry.off / (SIFT_PAGE_PAYLOAD as u64)) };
        let dp = BufPin::read(rel.raw(), 0, blk, BUF_LOCK_EXCL)?;
        // SAFETY: `poff` is inside page payload.
        let b = unsafe { dp.data.add(poff) };
        (Some(dp), b)
    };

    // SAFETY: `base` points to `SiftDvHeaderData` followed by optional v2 `SiftDvCoverage` and `SiftDvGranuleEntry`.
    unsafe {
        let hdr = &mut *base.cast::<CDvHeaderData>();
        let entries_off = if hdr.version == 2 && (hdr.flags & (1 << 5)) != 0 {
            ptr::read_unaligned(base.add(size_of::<CDvHeaderData>() + 8).cast::<u32>()) as usize
        } else {
            size_of::<CDvHeaderData>()
        };
        let gran = &*base.add(entries_off).cast::<CDvGranEntry>();
        if hdr.ndirty_granules != 1
            || (gran.kind & F2T_DVG_KIND_MASK) != F2T_DV_ARRAY16
            || gran.ndead != 2
        {
            return Err(err_msg(format!(
                "the test requires one granule with two dead rows (granules {} kind {} ndead {} len {} stream {})",
                hdr.ndirty_granules, gran.kind, gran.ndead, entry.len, hdr.stream_len
            )));
        }
        if first_row >= 0 {
            let fr = (first_row as u16).to_ne_bytes();
            ptr::copy_nonoverlapping(fr.as_ptr(), base.add(gran.payload_off as usize), 2);
        }
        let body = slice::from_raw_parts(base.add(12), (hdr.stream_len - 12) as usize);
        hdr.crc32c = crc32c(body);
        if !keep {
            entry.len = u64::from(hdr.stream_len);
        }
        entry.crc32c = crc32c(slice::from_raw_parts(base, entry.len as usize));
    }
    if let Some(dp) = dpin {
        dp.finish(true, true, None, false)?;
    }
    hpin.finish(true, true, None, false)?;
    Ok(SqlRet::Void)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn write_rewritten_part(
    rel: *mut c_void,
    part_id: u32,
    level: u8,
    hdr: &crate::f2d_storage_ffi::abi::CPartHeaderData,
    min_xid: u64,
    max_xid: u64,
    secdir: &[CSecDirEntry],
    sec_bufs: &[Vec<u8>],
) -> Result<CSiftPartDesc, SiftError> {
    let secs: Vec<CSecInput> = secdir
        .iter()
        .enumerate()
        .map(|(i, sd)| CSecInput {
            tag: sd.tag,
            flags: sd.flags & (SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_NO_CRC),
            _pad0: 0,
            data: sec_bufs[i].as_ptr().cast(),
            len: sec_bufs[i].len() as u64,
            inline_in_header: false,
            _pad1: [0; 7],
            fill: None,
            fill_arg: ptr::null_mut(),
        })
        .collect();
    // SAFETY: `CPartIn` is POD.
    let mut pin: CPartIn = unsafe { zeroed() };
    pin.part_id = part_id;
    pin.part_gen = manifest_new_gen(rel, 1)?;
    pin.level = u16::from(level);
    pin.ncols = hdr.ncols;
    pin.flags = hdr.flags & !SIFT_PART_FLAG_INLINE_STREAM;
    pin.nrows = hdr.nrows;
    pin.ngranules = hdr.ngranules;
    pin.granule_rows = hdr.granule_rows;
    pin.min_xid = min_xid;
    pin.max_xid = max_xid;
    pin.sections = secs.as_ptr();
    pin.nsections = secs.len() as c_int;
    part_write_rs(rel, &pin)
}

pub use super::check_rewrite::sql_check_rewrite;
