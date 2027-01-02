use crate::f2::storage::abi::PG_MAX_ALLOC_SIZE;
use crate::host::HostBytes;
use crate::storage::common::host_pfree;
use core::ffi::{CStr, c_char};
use core::ptr;
use sift_f2_wire::daymask::{
    Daymask, DaymaskBuilder, SIFT_DAYMASK_FLAG_USEC, SiftDaymaskGran, SiftDaymaskHdr, concat_daymasks,
};
use sift_pg_base::pg::PgBox;
use sift_pg_base::pg::mem::{alloc_typed, grow_typed};

/// C-ABI mirror of `SiftDayColIn` in `src/col/granule/granule.h` (prefix fields
/// needed for daymask extraction).
#[repr(C)]
#[derive(Debug)]
pub struct SiftDayColIn {
    pub kind: i32,
    pub i: *const i64,
    pub f: *const f64,
    pub s: *const *const c_char,
    pub slen: *const u32,
    pub isnull: *const bool,
    pub tag: *const u8,
}
/// C-ABI mirror of `SiftDaymask` in `src/col/f2/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDaymaskC {
    grans: *const SiftDaymaskGran,
    payload: *const u8,
    pub ngranules: u32,
    pub payload_len: u32,
    pub col: u16,
    pub is_usec: bool,
}
sift_pg_base::from_zeros!(SiftDaymaskC);
pub use sift_pg_col::host::types::SiftDaymaskBuilder;
fn daymask_err_cstr(msg: &str) -> &'static core::ffi::CStr {
    match msg {
        "the time daymask section is shorter than its header" => c"the time daymask section is shorter than its header",
        "the time daymask section has an unknown magic, version, or flags" => {
            c"the time daymask section has an unknown magic, version, or flags"
        }
        "the time daymask section header does not match its length or granules" => {
            c"the time daymask section header does not match its length or granules"
        }
        "an inline time daymask granule has span >= 64" => c"an inline time daymask granule has span >= 64",
        "a sparse time daymask granule has invalid count or span" => {
            c"a sparse time daymask granule has invalid count or span"
        }
        "a sparse time daymask granule extends past payload" => c"a sparse time daymask granule extends past payload",
        "a sparse time daymask granule offsets are out of order" => {
            c"a sparse time daymask granule offsets are out of order"
        }
        "a bitset time daymask granule has invalid word count" => {
            c"a bitset time daymask granule has invalid word count"
        }
        "a bitset time daymask granule extends past payload" => c"a bitset time daymask granule extends past payload",
        "a time daymask granule has an unknown mode" => c"a time daymask granule has an unknown mode",
        _ => c"the time daymask section is invalid",
    }
}
fn reserve_payload(b: &mut SiftDaymaskBuilder, extra: u64) -> bool {
    let need = b.plen.saturating_add(extra);
    if need > PG_MAX_ALLOC_SIZE as u64 {
        return false;
    }
    if need <= b.pcap {
        return true;
    }
    let base = if b.pcap != 0 { b.pcap * 2 } else { 256 };
    let ncap = need.max(base).next_power_of_two().min(PG_MAX_ALLOC_SIZE as u64);
    let Ok(next) = (unsafe { grow_typed(b.payload, ncap as usize) }) else { return false };
    b.payload = next;
    b.pcap = ncap;
    true
}
pub extern "C" fn sift_daymask_begin(col: u16, is_usec: bool) -> *mut SiftDaymaskBuilder {
    unsafe {
        let b =
            alloc_typed::<SiftDaymaskBuilder>(1, true).unwrap_or_else(|e| crate::storage::common::raise_sift_err(e));
        (*b).col = col;
        (*b).is_usec = is_usec;
        b
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_daymask_add_granule(b: *mut SiftDaymaskBuilder, col: *const SiftDayColIn, nrows: i32) {
    unsafe {
        if b.is_null() {
            return;
        }
        let br = &mut *b;
        if br.ng == br.gcap {
            let ncap = if br.gcap != 0 { br.gcap * 2 } else { 64 };
            br.grans =
                grow_typed(br.grans, ncap as usize).unwrap_or_else(|e| crate::storage::common::raise_sift_err(e));
            br.gcap = ncap;
        }
        let mut single = DaymaskBuilder::new(br.col, br.is_usec);
        if col.is_null() || nrows <= 0 {
            single.add_granule_slices(&[], None, None);
        } else {
            let c = &*col;
            if c.i.is_null() {
                single.add_granule_slices(&[], None, None);
            } else {
                let n = nrows as usize;
                let vals = sift_pg_base::guard::opt_slice(c.i, n);
                let isnull = if c.isnull.is_null() { None } else { Some(sift_pg_base::guard::opt_slice(c.isnull, n)) };
                let tags = if c.tag.is_null() { None } else { Some(sift_pg_base::guard::opt_slice(c.tag, n)) };
                single.add_granule_slices(vals, isnull, tags);
            }
        }
        let blob = single.finish().unwrap_or_else(|e| crate::storage::common::raise_sift_err(e));
        let Some(gran_tail) = blob.get(SiftDaymaskHdr::WIRE_SIZE..) else {
            return;
        };
        let Ok(mut entry) = SiftDaymaskGran::decode(gran_tail) else {
            return;
        };
        let payload_slice = blob.get(SiftDaymaskHdr::WIRE_SIZE + SiftDaymaskGran::WIRE_SIZE..).unwrap_or(&[]);
        if !payload_slice.is_empty() {
            if reserve_payload(br, payload_slice.len() as u64) {
                let off = br.plen;
                sift_pg_base::guard::copy_opt(
                    payload_slice.as_ptr(),
                    br.payload.add(off as usize),
                    payload_slice.len(),
                );
                br.plen += payload_slice.len() as u64;
                entry.data = off;
            } else {
                entry.mode = sift_f2_wire::daymask::SiftDaymaskMode::Full as u8;
                entry.span = 0;
                entry.count = 0;
                entry.data = 0;
            }
        }
        ptr::write(br.grans.add(br.ng as usize), entry);
        br.ng += 1;
    }
}
pub fn sift_daymask_finish(b: PgBox<'_, SiftDaymaskBuilder>) -> Option<HostBytes> {
    let hdr = SiftDaymaskHdr {
        magic: sift_f2_wire::daymask::SIFT_DAYMASK_MAGIC,
        version: sift_f2_wire::daymask::SIFT_DAYMASK_VERSION,
        col: b.col,
        ngranules: b.ng,
        flags: if b.is_usec { SIFT_DAYMASK_FLAG_USEC } else { 0 },
        payload_len: b.plen as u32,
        pad: 0,
    };
    let end = SiftDaymaskHdr::WIRE_SIZE + b.ng as usize * SiftDaymaskGran::WIRE_SIZE;
    unsafe {
        let mut bytes =
            HostBytes::zeroed(end + b.plen as usize).unwrap_or_else(|e| crate::storage::common::raise_sift_err(e));
        let _ = hdr.encode(&mut bytes[..SiftDaymaskHdr::WIRE_SIZE]);
        bytes[SiftDaymaskHdr::WIRE_SIZE..end]
            .copy_from_slice(sift_pg_base::guard::opt_slice(b.grans.cast(), end - SiftDaymaskHdr::WIRE_SIZE));
        bytes[end..].copy_from_slice(sift_pg_base::guard::opt_slice(b.payload, b.plen as usize));
        host_pfree(b.grans);
        host_pfree(b.payload);
        Some(bytes)
    }
}
pub fn sift_daymask_open(bytes: &[u8], ngranules: u32) -> Result<SiftDaymaskC, &'static CStr> {
    let parsed = Daymask::open(bytes, ngranules).map_err(|e| daymask_err_cstr(&e.damage_text()))?;
    let grans = &bytes[SiftDaymaskHdr::WIRE_SIZE..];
    let payload = &grans[parsed.ngranules() as usize * SiftDaymaskGran::WIRE_SIZE..];
    Ok(SiftDaymaskC {
        grans: grans.as_ptr().cast(),
        payload: payload.as_ptr(),
        ngranules: parsed.ngranules(),
        payload_len: payload.len() as u32,
        col: parsed.col(),
        is_usec: parsed.is_usec(),
    })
}
pub fn sift_daymask_verify(bytes: &[u8], ngranules: u32) -> Result<(), &'static CStr> {
    Daymask::verify(bytes, ngranules).map(|_| ()).map_err(|e| daymask_err_cstr(&e.damage_text()))
}
pub fn sift_daymask_concat(blobs: &[&[u8]]) -> Result<HostBytes, sift_host::SiftError> {
    HostBytes::copy(&concat_daymasks(blobs)?)
}
pub fn sift_daymask_overlaps(dm: Option<&SiftDaymaskC>, g: u32, lo_val: i64, hi_val: i64) -> bool {
    unsafe {
        let Some(d) = dm else { return true };
        if g >= d.ngranules || d.grans.is_null() {
            return true;
        }
        let gbytes = (d.ngranules as usize) * SiftDaymaskGran::WIRE_SIZE;
        let grans_base = d.grans.cast::<u8>();
        let expected_payload = grans_base.add(gbytes);
        if d.payload == expected_payload {
            let total = SiftDaymaskHdr::WIRE_SIZE + gbytes + (d.payload_len as usize);
            let blob = sift_pg_base::guard::opt_slice(grans_base.sub(SiftDaymaskHdr::WIRE_SIZE), total);
            if let Ok(parsed) = Daymask::open(blob, d.ngranules) {
                return parsed.overlaps(g, lo_val, hi_val);
            }
        }
        if lo_val > hi_val {
            return false;
        }
        let e = ptr::read_unaligned(d.grans.add(g as usize));
        let mut synthetic =
            Vec::with_capacity(SiftDaymaskHdr::WIRE_SIZE + SiftDaymaskGran::WIRE_SIZE + (d.payload_len as usize));
        let hdr = SiftDaymaskHdr {
            magic: sift_f2_wire::daymask::SIFT_DAYMASK_MAGIC,
            version: sift_f2_wire::daymask::SIFT_DAYMASK_VERSION,
            col: d.col,
            ngranules: 1,
            flags: if d.is_usec { SIFT_DAYMASK_FLAG_USEC } else { 0 },
            payload_len: d.payload_len,
            pad: 0,
        };
        synthetic.resize(SiftDaymaskHdr::WIRE_SIZE + SiftDaymaskGran::WIRE_SIZE, 0);
        let _ = hdr.encode(&mut synthetic[..SiftDaymaskHdr::WIRE_SIZE]);
        let _ = e.encode(&mut synthetic[SiftDaymaskHdr::WIRE_SIZE..]);
        if d.payload_len > 0 && !d.payload.is_null() {
            let p = sift_pg_base::guard::opt_slice(d.payload, d.payload_len as usize);
            synthetic.extend_from_slice(p);
        }
        Daymask::open(&synthetic, 1).map_or(true, |parsed| parsed.overlaps(0, lo_val, hi_val))
    }
}
