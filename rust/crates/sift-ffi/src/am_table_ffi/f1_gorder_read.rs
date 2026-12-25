//! C-ABI FFI exports for Format 1 global-order block decoding (`src/col/f1/gorder/gorder.h`),
//! replacing `src/col/f1/gorder/read.c`. Backed by `sift-codec` and `f1_gquant`.

use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::align::align8_u64;
use sift_abi::varint::unzigzag;

use crate::am_table_ffi::f1_dict_ser::perm_bits;
use crate::am_table_ffi::f1_gorder_seek::{
    SIFT_CGORD_GRP_PACKED, SIFT_CGORD_POS, SIFT_CGORD_SEEK, SIFT_CGORD_SUB, SIFT_CGORD_SUBS,
    SiftCGOrdDirC, SiftCGOrdGrpC,
};
use crate::am_table_ffi::f1_ktab::SIFT_COL_MAX_COLS;
use crate::abi::consts::SIFT_GQ_Q;

pub const SIFT_CGORD_MAGIC: u32 = 0x4447_4F43;
pub const SIFT_CGORD_VERSION: u32 = 1;
pub const SIFT_CGORD_VERSION_GROUP: u32 = 2;
pub const SIFT_CGORD_VERSION_TEXT: u32 = 3;
pub const SIFT_CGORD_VERSION_COMPACT: u32 = 4;
pub const SIFT_CGORD_VERSION_TEXTPERM: u32 = 5;
pub const SIFT_CGORD_VERSION_GROUPQ: u32 = 6;
pub const SIFT_CGORD_GAPS: u32 = 1;
pub const SIFT_CGORD_COMPACT: u32 = 2;
pub const SIFT_CGORD_TIES: u32 = 4;
pub const SIFT_CGORD_ROWS: u32 = 1024;
pub const SIFT_CGORD_ROWS_FINE: u32 = 512;
pub const SIFT_CGORD_HDR: u64 = 32;
pub const SIFT_CGORD_DIRENT: u64 = 24;
pub const SIFT_CGORD_GRPENT: u64 = 24;
pub const SIFT_CGORD_STR_BLK: u32 = 16;
pub const SIFT_CGORD_STR_MAX: usize = 256;
pub const SIFT_CGORD_ENDS: u32 = 4096;
pub const SIFT_CGORD_RUNS_SHIFT: u32 = 16;

/// C-ABI mirror of `SiftCGOrdHdr` in `src/col/f1/gorder/gorder.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCGOrdHdrC {
    pub entries: u32,
    pub values: u32,
    pub chunks: u32,
    pub crows: u32,
    pub ngroups: u32,
    pub gcol: c_int,
    pub collid: u32,
    pub strbytes: u32,
    pub head: u32,
    pub vtotal: u32,
    pub quant: u32,
    pub strperm: bool,
    pub gbits: u8,
    pub sbits: u8,
}

/// C-ABI mirror of `SiftCStrPos` in `src/col/f1/gorder/gorder.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCStrPosC {
    pub next: u32,
    pub pos: u32,
    pub olen: u32,
}

/// C-ABI mirror of `SiftCGOrdGrpRun` in `src/col/f1/gorder/gorder.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCGOrdGrpRunC {
    pub vnext: u32,
    pub nnext: u32,
    pub prev: i64,
    pub started: bool,
}

/// C-ABI mirror of `SiftCGOrdSeek` in `src/col/f1/gorder/gorder.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCGOrdSeekC {
    pub kb: *const u8,
    pub ab: *const u8,
    pub m: u32,
    pub nb: u32,
    pub ob: u32,
    pub wa: u32,
    pub scale: u64,
    pub amin: u64,
    pub fence: [i64; SIFT_CGORD_SUBS],
    pub koff: [u32; SIFT_CGORD_SUBS + 1],
    pub aoff: [u32; SIFT_CGORD_SUBS + 1],
    pub kw: *const u8,
    pub am: *const u8,
}

#[inline]
const fn grp_gbits(w7: u32) -> u32 {
    if (w7 & SIFT_CGORD_GRP_PACKED) != 0 {
        (w7 >> 17) & 63
    } else {
        0
    }
}

#[inline]
const fn grp_sbits(w7: u32) -> u32 {
    if (w7 & SIFT_CGORD_GRP_PACKED) != 0 {
        (w7 >> 23) & 63
    } else {
        0
    }
}

#[inline]
const fn grp_flags_bad(w7: u32) -> bool {
    if (w7 & SIFT_CGORD_GRP_PACKED) != 0 {
        let g = grp_gbits(w7);
        let s = grp_sbits(w7);
        g == 0 || g > 32 || s == 0 || s > 32
    } else {
        (w7 >> 17) != 0
    }
}

#[inline]
fn grp_bytes(ng: u32, gbits: u32, sbits: u32) -> u64 {
    if gbits == 0 {
        u64::from(ng) * SIFT_CGORD_GRPENT
    } else {
        align8_u64(16 + (u64::from(ng) * u64::from(gbits + sbits)).div_ceil(8))
    }
}

#[inline]
fn anchor_bytes(n: u32) -> u64 {
    if n == 0 {
        0
    } else {
        align8_u64(u64::from(n) * 2) + u64::from(n) * 8
    }
}

#[inline]
fn get_varint_upto(b: &[u8], pos: usize, max_bits: u32) -> Option<(u64, usize)> {
    let mut v = 0u64;
    let mut sh = 0u32;
    let mut i = pos;
    while i < b.len() && sh < max_bits {
        let byte = b[i];
        v |= u64::from(byte & 0x7F) << sh;
        i += 1;
        if (byte & 0x80) == 0 {
            return Some((v, i));
        }
        sh += 7;
    }
    None
}

#[inline]
unsafe fn bits_get(p: *const u8, bit: u64, w: u32) -> u64 {
    if w == 0 {
        return 0;
    }
    if w > 56 {
        // SAFETY: recursive halves stay within caller's padded buffer.
        return unsafe { bits_get(p, bit, 32) | (bits_get(p, bit + 32, w - 32) << 32) };
    }
    let mut v = 0u64;
    // SAFETY: caller guarantees 8 readable bytes past end of bit string.
    unsafe {
        ptr::copy_nonoverlapping(p.add((bit >> 3) as usize), (&raw mut v).cast::<u8>(), 8);
    }
    (u64::from_le(v) >> (bit & 7)) & ((1u64 << w) - 1)
}

unsafe fn read_4_u32(sec: *const u8, strbytes: u32) -> Option<[u32; 4]> {
    if sec.is_null() || (strbytes as usize) < 16 {
        return None;
    }
    // SAFETY: `sec` has at least 16 readable bytes.
    let b = unsafe { core::slice::from_raw_parts(sec, 16) };
    Some([
        u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
        u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
        u32::from_le_bytes([b[12], b[13], b[14], b[15]]),
    ])
}

/// # Safety
/// `sec`, `h`, `nstr`, `nblk` must be valid pointers.
pub unsafe extern "C" fn sift_cgord_str_head(
    sec: *const u8,
    h: *const SiftCGOrdHdrC,
    nstr: *mut u32,
    nblk: *mut u32,
) -> bool {
    if h.is_null() || nstr.is_null() || nblk.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `h` and `sec[..h.strbytes]`.
    let hr = unsafe { &*h };
    // SAFETY: `sec` covers `hr.strbytes`.
    let Some([w0, w1, w2, w3]) = (unsafe { read_4_u32(sec, hr.strbytes) }) else {
        return false;
    };
    if w1 != SIFT_CGORD_STR_BLK
        || w2 != w0.div_ceil(w1)
        || w3 != 0
        || 16 + (u64::from(w2) + 1) * 4 > u64::from(hr.strbytes)
    {
        return false;
    }
    // SAFETY: `nstr` and `nblk` are writable.
    unsafe {
        *nstr = w0;
        *nblk = w2;
    }
    true
}

/// # Safety
/// `sec`, `h`, `nstr`, `bits` must be valid pointers.
pub unsafe extern "C" fn sift_cgord_perm_head(
    sec: *const u8,
    h: *const SiftCGOrdHdrC,
    nstr: *mut u32,
    bits: *mut u32,
) -> bool {
    if h.is_null() || nstr.is_null() || bits.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `h`.
    let hr = unsafe { &*h };
    // SAFETY: `sec` covers `hr.strbytes`.
    let Some([w0, w1, w2, w3]) = (unsafe { read_4_u32(sec, hr.strbytes) }) else {
        return false;
    };
    let expect = align8_u64(16 + (u64::from(w0) * u64::from(w1)).div_ceil(8));
    if w1 != perm_bits(w0) || w2 != 0 || w3 != 0 || u64::from(hr.strbytes) != expect {
        return false;
    }
    // SAFETY: `nstr` and `bits` are writable.
    unsafe {
        *nstr = w0;
        *bits = w1;
    }
    true
}

/// # Safety
/// `b` (`len` bytes), `st`, `out` (`SIFT_CGORD_STR_MAX` bytes), `slen` must be valid.
pub unsafe extern "C" fn sift_cgord_str_get(
    b: *const u8,
    len: u32,
    st: *mut SiftCStrPosC,
    idx: u32,
    out: *mut c_char,
    slen: *mut u32,
) -> bool {
    if b.is_null() || st.is_null() || out.is_null() || slen.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `b` has `len` readable bytes and `st`/`out` are valid.
    let bytes = unsafe { core::slice::from_raw_parts(b, len as usize) };
    // SAFETY: `st` is writable.
    let sr = unsafe { &mut *st };
    if idx + 1 < sr.next {
        *sr = SiftCStrPosC::default();
    }
    let mut pos = sr.pos as usize;
    let mut olen = sr.olen as usize;
    let mut i = sr.next;
    while i <= idx {
        let Some((sh_v, p1)) = get_varint_upto(bytes, pos, 35) else {
            return false;
        };
        let Some((own_v, p2)) = get_varint_upto(bytes, p1, 35) else {
            return false;
        };
        let shared = sh_v as usize;
        let own = own_v as usize;
        pos = p2;
        if shared > olen
            || shared.saturating_add(own) >= SIFT_CGORD_STR_MAX
            || pos.saturating_add(own) > bytes.len()
        {
            return false;
        }
        if own > 0 {
            // SAFETY: `shared + own < SIFT_CGORD_STR_MAX` and `pos + own <= len`.
            unsafe {
                ptr::copy_nonoverlapping(
                    bytes.as_ptr().add(pos),
                    out.cast::<u8>().add(shared),
                    own,
                );
            }
        }
        pos += own;
        olen = shared + own;
        *sr = SiftCStrPosC {
            next: i + 1,
            pos: pos as u32,
            olen: olen as u32,
        };
        i += 1;
    }
    // SAFETY: `slen` is writable.
    unsafe { *slen = olen as u32 };
    true
}

/// # Safety
/// `blk` must have `len` readable bytes; `h` must be writable.
pub unsafe extern "C" fn sift_cgord_head(blk: *const u8, len: u64, h: *mut SiftCGOrdHdrC) -> bool {
    if blk.is_null() || h.is_null() || len < SIFT_CGORD_HDR {
        return false;
    }
    // SAFETY: `blk` has at least 32 readable bytes.
    let b = unsafe { core::slice::from_raw_parts(blk, 32) };
    let mut w = [0u32; 8];
    for (i, slot) in w.iter_mut().enumerate() {
        *slot = u32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]);
    }
    let grouped = w[1] == SIFT_CGORD_VERSION_GROUP || w[1] == SIFT_CGORD_VERSION_GROUPQ;
    let text = w[1] == SIFT_CGORD_VERSION_TEXT || w[1] == SIFT_CGORD_VERSION_TEXTPERM;
    if w[1] == SIFT_CGORD_VERSION_COMPACT {
        let expect_chunks = u64::from(w[2]).div_ceil(u64::from(w[5])) as u32;
        if w[0] != SIFT_CGORD_MAGIC
            || w[3] > w[2]
            || w[5] != SIFT_CGORD_ROWS_FINE
            || w[6] < 1
            || w[6] > 16
            || w[7] != 0
            || w[4] != expect_chunks
            || SIFT_CGORD_HDR + u64::from(w[4]) * SIFT_CGORD_DIRENT > len
        {
            return false;
        }
        // SAFETY: `h` is writable.
        unsafe {
            *h = SiftCGOrdHdrC {
                entries: w[2],
                values: w[3],
                chunks: w[4],
                crows: w[5],
                ngroups: 0,
                gcol: -1,
                collid: 0,
                strbytes: 0,
                head: 0,
                vtotal: 0,
                quant: w[6],
                strperm: false,
                gbits: 0,
                sbits: 0,
            };
        }
        return true;
    }
    if w[0] != SIFT_CGORD_MAGIC
        || (w[1] != SIFT_CGORD_VERSION && !grouped && !text)
        || w[3] > w[2]
        || (w[5] != SIFT_CGORD_ROWS && w[5] != SIFT_CGORD_ROWS_FINE)
    {
        return false;
    }
    let spec_bad = if grouped {
        w[6] == 0
            || (w[7] & 0xFFFF) == 0
            || (w[7] & 0xFFFF) as usize > SIFT_COL_MAX_COLS
            || (w[7] >> 29) != 0
            || grp_flags_bad(w[7])
    } else if text {
        w[7] == 0 || !w[7].is_multiple_of(8)
    } else if w[7] == 0 {
        w[6] != 0
    } else {
        w[6] > w[3]
            || w[7] <= w[3]
            || w[3] - w[6] > SIFT_CGORD_ENDS
            || w[6] > SIFT_CGORD_ENDS
            || w[2] - w[3] > SIFT_CGORD_ENDS
    };
    let expect_chunks = u64::from(w[2]).div_ceil(u64::from(w[5])) as u32;
    let tail_bytes = if text {
        u64::from(w[7])
    } else if grouped {
        grp_bytes(w[6], grp_gbits(w[7]), grp_sbits(w[7]))
    } else {
        0
    };
    if spec_bad
        || w[4] != expect_chunks
        || SIFT_CGORD_HDR + u64::from(w[4]) * SIFT_CGORD_DIRENT + tail_bytes > len
    {
        return false;
    }
    // SAFETY: `h` is writable.
    unsafe {
        *h = SiftCGOrdHdrC {
            entries: w[2],
            values: w[3],
            chunks: w[4],
            crows: w[5],
            ngroups: if grouped { w[6] } else { 0 },
            gcol: if grouped {
                (w[7] & 0xFFFF) as c_int - 1
            } else {
                -1
            },
            collid: if text { w[6] } else { 0 },
            strbytes: if text { w[7] } else { 0 },
            head: if !grouped && !text { w[6] } else { 0 },
            vtotal: if !grouped && !text { w[7] } else { 0 },
            quant: if w[1] == SIFT_CGORD_VERSION_GROUPQ {
                SIFT_GQ_Q
            } else {
                0
            },
            strperm: w[1] == SIFT_CGORD_VERSION_TEXTPERM,
            gbits: if grouped { grp_gbits(w[7]) as u8 } else { 0 },
            sbits: if grouped { grp_sbits(w[7]) as u8 } else { 0 },
        };
    }
    true
}

/// # Safety
/// `h`, `st`, and `e` (`n` entries) must be valid.
pub unsafe extern "C" fn sift_cgord_groups_check(
    h: *const SiftCGOrdHdrC,
    st: *mut SiftCGOrdGrpRunC,
    e: *const SiftCGOrdGrpC,
    n: u32,
) -> bool {
    if h.is_null() || st.is_null() || (n > 0 && e.is_null()) {
        return false;
    }
    // SAFETY: caller guarantees valid `h`, `st`, and `e[..n]`.
    let hr = unsafe { &*h };
    // SAFETY: `st` is writable.
    let sr = unsafe { &mut *st };
    let gs = if n == 0 {
        &[][..]
    } else {
        // SAFETY: `e` has `n` entries.
        unsafe { core::slice::from_raw_parts(e, n as usize) }
    };
    for g in gs {
        if (sr.started && g.group <= sr.prev)
            || g.vstart != sr.vnext
            || g.nstart != sr.nnext
            || (g.vcount == 0 && g.ncount == 0)
            || u64::from(g.vstart) + u64::from(g.vcount) > u64::from(hr.values)
            || u64::from(g.nstart) + u64::from(g.ncount) > u64::from(hr.entries)
        {
            return false;
        }
        sr.prev = g.group;
        sr.started = true;
        sr.vnext += g.vcount;
        sr.nnext += g.ncount;
    }
    true
}

/// # Safety
/// `h` and `st` must be valid.
pub unsafe extern "C" fn sift_cgord_groups_done(
    h: *const SiftCGOrdHdrC,
    st: *const SiftCGOrdGrpRunC,
) -> bool {
    if h.is_null() || st.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `h` and `st`.
    let (hr, sr) = unsafe { (&*h, &*st) };
    sr.vnext == hr.values && sr.nnext == hr.entries
}

/// # Safety
/// `ent` (24 bytes), `h`, and `d` must be valid.
pub unsafe extern "C" fn sift_cgord_dirent(
    ent: *const u8,
    h: *const SiftCGOrdHdrC,
    len: u64,
    c: u32,
    d: *mut SiftCGOrdDirC,
) -> bool {
    if ent.is_null() || h.is_null() || d.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `h`.
    let hr = unsafe { &*h };
    if c >= hr.chunks {
        return false;
    }
    // SAFETY: `ent` has 24 readable bytes.
    let b = unsafe { core::slice::from_raw_parts(ent, 24) };
    let dir = SiftCGOrdDirC {
        first: i64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
        off: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
        klen: u32::from_le_bytes([b[12], b[13], b[14], b[15]]),
        alen: u32::from_le_bytes([b[16], b[17], b[18], b[19]]),
        pad: u32::from_le_bytes([b[20], b[21], b[22], b[23]]),
    };
    // SAFETY: `d` is writable.
    unsafe { *d = dir };
    let pad = dir.pad;
    let allowed = SIFT_CGORD_GAPS
        | SIFT_CGORD_COMPACT
        | SIFT_CGORD_TIES
        | SIFT_CGORD_SEEK
        | if hr.gcol >= 0 { SIFT_CGORD_POS } else { 0 }
        | 0xF00u32
        | if hr.gcol >= 0 { 0xFF_0000u32 } else { 0 };
    let anchors = (pad >> SIFT_CGORD_RUNS_SHIFT) & 0xFF;
    let ob = (pad >> 8) & 0xF;
    let pad_ok = pad == 0
        || ((pad & !allowed) == 0
            && ((pad & SIFT_CGORD_POS) == 0
                || (pad == (SIFT_CGORD_POS | (1u32 << 8))
                    && dir.alen == 8
                    && hr.crows == SIFT_CGORD_ROWS_FINE))
            && (anchors == 0 || (pad & SIFT_CGORD_COMPACT) != 0)
            && !((pad & SIFT_CGORD_COMPACT) != 0
                && ((pad & SIFT_CGORD_GAPS) != 0 || hr.quant == 0))
            && ((pad & SIFT_CGORD_TIES) == 0 || (pad & SIFT_CGORD_COMPACT) != 0)
            && ((pad & SIFT_CGORD_SEEK) == 0
                || ((pad & (SIFT_CGORD_GAPS | SIFT_CGORD_COMPACT | SIFT_CGORD_TIES)) == 0
                    && hr.crows == SIFT_CGORD_ROWS_FINE))
            && (1..=9).contains(&ob));
    let end = u64::from(dir.off)
        + align8_u64(u64::from(dir.klen))
        + align8_u64(u64::from(dir.alen))
        + anchor_bytes(anchors);
    pad_ok
        && dir.off.is_multiple_of(8)
        && end <= len
        && u64::from(dir.off) >= SIFT_CGORD_HDR + u64::from(hr.chunks) * SIFT_CGORD_DIRENT
}

/// # Safety
/// `blk` and `h` must be valid.
pub unsafe extern "C" fn sift_cgord_has_seek(blk: *const u8, h: *const SiftCGOrdHdrC) -> bool {
    if blk.is_null() || h.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `h` and `blk` covering the directory.
    let hr = unsafe { &*h };
    for c in 0..hr.chunks {
        let off = (SIFT_CGORD_HDR + u64::from(c) * SIFT_CGORD_DIRENT + 20) as usize;
        // SAFETY: directory entry lies within `blk`.
        let b = unsafe { core::slice::from_raw_parts(blk.add(off), 4) };
        let pad = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        if (pad & (SIFT_CGORD_SEEK | SIFT_CGORD_POS)) != 0 {
            return true;
        }
    }
    false
}

/// # Safety
/// `h` must be valid.
pub unsafe extern "C" fn sift_cgord_grp_bytes(h: *const SiftCGOrdHdrC) -> u64 {
    if h.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `h`.
    let hr = unsafe { &*h };
    grp_bytes(hr.ngroups, u32::from(hr.gbits), u32::from(hr.sbits))
}

/// # Safety
/// `h`, `off`, `len` must be valid.
pub unsafe extern "C" fn sift_cgord_grp_span(
    h: *const SiftCGOrdHdrC,
    i: u32,
    n: u32,
    off: *mut u64,
    len: *mut u32,
) {
    if h.is_null() || off.is_null() || len.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `h`.
    let hr = unsafe { &*h };
    let w = u64::from(hr.gbits) + u64::from(hr.sbits);
    let last = if i + n < hr.ngroups { i + n } else { i + n - 1 };
    let lo_byte = (u64::from(i) * w) >> 3;
    let hi_byte = (u64::from(last) * w) >> 3;
    // SAFETY: `off` and `len` are writable.
    unsafe {
        *off = 8 + lo_byte;
        *len = (hi_byte - lo_byte) as u32 + 8;
    }
}

/// # Safety
/// `h`, `win`, and `out` (`n` entries) must be valid.
pub unsafe extern "C" fn sift_cgord_grp_unpack(
    h: *const SiftCGOrdHdrC,
    first: i64,
    i: u32,
    n: u32,
    win: *const u8,
    out: *mut SiftCGOrdGrpC,
) {
    if h.is_null() || win.is_null() || out.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `h`, `win`, and `out[..n]`.
    let hr = unsafe { &*h };
    let gb = u32::from(hr.gbits);
    let sb = u32::from(hr.sbits);
    let w = u64::from(gb + sb);
    let mut bit = (u64::from(i) * w) & 7;
    // SAFETY: `win` covers the span returned by `sift_cgord_grp_span`.
    let mut start = unsafe { bits_get(win, bit + u64::from(gb), sb) } as u32;
    for k in 0..n {
        let next = if i + k + 1 < hr.ngroups {
            // SAFETY: within `win`.
            unsafe { bits_get(win, bit + w + u64::from(gb), sb) as u32 }
        } else {
            hr.values
        };
        // SAFETY: within `win`.
        let gdist = unsafe { bits_get(win, bit, gb) };
        // SAFETY: `k < n`.
        unsafe {
            *out.add(k as usize) = SiftCGOrdGrpC {
                group: first.wrapping_add(gdist as i64),
                vstart: start,
                vcount: next - start,
                nstart: hr.values,
                ncount: 0,
            };
        }
        start = next;
        bit += w;
    }
}

unsafe fn seek_open_keys(
    s: &mut SiftCGOrdSeekC,
    kb: *const u8,
    klen: u32,
    m: u32,
    first: i64,
) -> bool {
    let nb = m.div_ceil(SIFT_CGORD_SUB as u32);
    if kb.is_null() || m == 0 || (nb as usize) > SIFT_CGORD_SUBS || klen < 2 {
        return false;
    }
    // SAFETY: caller guarantees `kb` has `klen` readable bytes (+ `SIFT_COL_PAD`).
    let bytes = unsafe { core::slice::from_raw_parts(kb, klen as usize) };
    let fw = u32::from(bytes[0]);
    let fzz = ((bytes[1] >> 1) & 1) != 0;
    s.scale = 1;
    let mut p = 2usize;
    if (bytes[1] & 1) != 0 {
        if (klen as usize) < p + 8 {
            return false;
        }
        s.scale = u64::from_le_bytes([
            bytes[p],
            bytes[p + 1],
            bytes[p + 2],
            bytes[p + 3],
            bytes[p + 4],
            bytes[p + 5],
            bytes[p + 6],
            bytes[p + 7],
        ]);
        p += 8;
        if s.scale < 2 {
            return false;
        }
    }
    s.kb = kb;
    s.m = m;
    s.nb = nb;
    // SAFETY: `p <= klen`.
    s.kw = unsafe { kb.add(p) };
    p += nb as usize;
    let fence_bytes = ((u64::from(nb - 1) * u64::from(fw)).div_ceil(8)) as usize;
    if fw > 64 || p + fence_bytes > (klen as usize) {
        return false;
    }
    s.fence[0] = first;
    for b in 1..(nb as usize) {
        // SAFETY: `kb.add(p)` has `fence_bytes` + pad readable.
        let v = unsafe { bits_get(kb.add(p), ((b - 1) as u64) * u64::from(fw), fw) };
        let delta = if fzz {
            unzigzag(v) as u64
        } else {
            v.wrapping_mul(s.scale)
        };
        s.fence[b] = (s.fence[b - 1] as u64).wrapping_add(delta) as i64;
    }
    let mut at = (p + fence_bytes) as u32;
    for b in 0..(nb as usize) {
        let n = (SIFT_CGORD_SUB as u32).min(m - (b as u32) * (SIFT_CGORD_SUB as u32));
        // SAFETY: `b < nb` within `s.kw`.
        let w = u32::from(unsafe { *s.kw.add(b) } & 0x7F);
        if w > 64 {
            return false;
        }
        s.koff[b] = at;
        at += ((u64::from(n - 1) * u64::from(w)).div_ceil(8)) as u32;
    }
    s.koff[nb as usize] = at;
    at <= klen
}

/// # Safety
/// `s`, `kb`, `ab` must be valid padded buffers.
pub unsafe extern "C" fn sift_cgord_seek_open(
    s: *mut SiftCGOrdSeekC,
    kb: *const u8,
    klen: u32,
    ab: *const u8,
    alen: u32,
    pad: u32,
    m: u32,
    first: i64,
) -> bool {
    if s.is_null() || ab.is_null() {
        return false;
    }
    // SAFETY: `s` is writable.
    let sr = unsafe { &mut *s };
    let nb = m.div_ceil(SIFT_CGORD_SUB as u32);
    // SAFETY: `kb` is readable for `klen` (+ pad).
    if !unsafe { seek_open_keys(sr, kb, klen, m, first) } || alen < 9 + 2 * nb {
        return false;
    }
    // SAFETY: `ab` is readable for `alen` (+ pad).
    let abytes = unsafe { core::slice::from_raw_parts(ab, alen as usize) };
    sr.ab = ab;
    sr.ob = (pad >> 8) & 0xF;
    sr.wa = u32::from(abytes[0]);
    sr.amin = u64::from_le_bytes([
        abytes[1], abytes[2], abytes[3], abytes[4], abytes[5], abytes[6], abytes[7], abytes[8],
    ]);
    // SAFETY: `alen >= 9 + 2 * nb`.
    sr.am = unsafe { ab.add(9) };
    if sr.wa > 56 {
        return false;
    }
    let mut at = 9 + 2 * nb;
    for b in 0..(nb as usize) {
        let gw = abytes[9 + 2 * b];
        if gw != 0xFF && gw > 56 {
            return false;
        }
        sr.aoff[b] = at;
        at += u32::from(abytes[9 + 2 * b + 1]);
    }
    sr.aoff[nb as usize] = at;
    at <= alen
}

/// # Safety
/// `s` must be initialized by `sift_cgord_seek_open` or `sift_cgord_pos_open`.
pub unsafe extern "C" fn sift_cgord_seek_fence(
    s: *const SiftCGOrdSeekC,
    mut lo: u32,
    mut hi: u32,
    key: i64,
    after: bool,
) -> u32 {
    if s.is_null() {
        return lo;
    }
    // SAFETY: caller guarantees valid `s`.
    let sr = unsafe { &*s };
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let f = sr.fence[mid as usize];
        if if after { f <= key } else { f < key } {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

/// # Safety
/// `s`, `kb`, `ab` must be valid.
pub unsafe extern "C" fn sift_cgord_pos_open(
    s: *mut SiftCGOrdSeekC,
    kb: *const u8,
    klen: u32,
    ab: *const u8,
    alen: u32,
    m: u32,
) -> bool {
    if s.is_null() || ab.is_null() || alen != 8 {
        return false;
    }
    // SAFETY: `ab` has 8 readable bytes.
    let b = unsafe { core::slice::from_raw_parts(ab, 4) };
    let first = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    // SAFETY: `s` is writable.
    let sr = unsafe { &mut *s };
    sr.ab = ptr::null();
    // SAFETY: `kb` has `klen` readable bytes (+ pad).
    unsafe { seek_open_keys(sr, kb, klen, m, i64::from(first)) }
}

unsafe fn seek_decode_keys(s: &SiftCGOrdSeekC, b: usize, n: usize, key: *mut i64) {
    // SAFETY: `b < s.nb` and `s.kw`/`s.kb` validated in `seek_open_keys`.
    let kw = unsafe { *s.kw.add(b) };
    let w = u32::from(kw & 0x7F);
    let zz = (kw >> 7) != 0;
    let mut k = s.fence[b] as u64;
    let mut bit = 0u64;
    // SAFETY: `s.koff[b] <= klen`.
    let p = unsafe { s.kb.add(s.koff[b] as usize) };
    // SAFETY: `key` has `n >= 1` writable entries.
    unsafe { *key = s.fence[b] };
    for i in 1..n {
        // SAFETY: within validated sub-block + pad.
        let v = unsafe { bits_get(p, bit, w) };
        let delta = if zz {
            unzigzag(v) as u64
        } else {
            v.wrapping_mul(s.scale)
        };
        k = k.wrapping_add(delta);
        // SAFETY: `i < n`.
        unsafe { *key.add(i) = k as i64 };
        bit += u64::from(w);
    }
}

/// # Safety
/// `s` must be opened by `sift_cgord_pos_open`; `pos` must cover `b * 32..`.
pub unsafe extern "C" fn sift_cgord_pos_decode(s: *const SiftCGOrdSeekC, b: u32, pos: *mut i64) {
    if s.is_null() || pos.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `s` and `pos`.
    let sr = unsafe { &*s };
    let base = (b as usize) * SIFT_CGORD_SUB;
    let n = SIFT_CGORD_SUB.min((sr.m as usize) - base);
    // SAFETY: `pos.add(base)` has `n` writable entries.
    unsafe { seek_decode_keys(sr, b as usize, n, pos.add(base)) };
}

unsafe fn seek_sub(s: &SiftCGOrdSeekC, b: usize, n: usize, key: *mut i64, addr: *mut u64) -> bool {
    // SAFETY: `b < s.nb`.
    let gw = u32::from(unsafe { *s.am.add(2 * b) });
    // SAFETY: `b < s.nb`.
    let max_bytes = u64::from(unsafe { *s.am.add(2 * b + 1) });
    let mask = (1u64 << s.ob) - 1;
    // SAFETY: `s.aoff[b] <= alen`.
    let p = unsafe { s.ab.add(s.aoff[b] as usize) };
    // SAFETY: `key` has `n` writable entries.
    unsafe { seek_decode_keys(s, b, n, key) };
    let mut bit = 0u64;
    let mut prev = 0u64;
    for i in 0..n {
        // SAFETY: `key[..n]` was just initialized above.
        let same_key = i > 0 && unsafe { *key.add(i) == *key.add(i - 1) };
        if gw != 0xFF && same_key {
            // SAFETY: within validated sub-block + pad.
            prev = prev.wrapping_add(unsafe { bits_get(p, bit, gw) } + 1);
            bit += u64::from(gw);
        } else {
            // SAFETY: within validated sub-block + pad.
            prev = s.amin.wrapping_add(unsafe { bits_get(p, bit, s.wa) });
            bit += u64::from(s.wa);
        }
        // SAFETY: `i < n`.
        unsafe { *addr.add(i) = ((prev >> s.ob) << 16) | (prev & mask) };
    }
    bit <= max_bytes * 8
}

/// # Safety
/// `s`, `key`, `addr` must be valid.
pub unsafe extern "C" fn sift_cgord_seek_decode(
    s: *const SiftCGOrdSeekC,
    b: u32,
    key: *mut i64,
    addr: *mut u64,
) -> bool {
    if s.is_null() || key.is_null() || addr.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `s`.
    let sr = unsafe { &*s };
    let base = (b as usize) * SIFT_CGORD_SUB;
    let n = SIFT_CGORD_SUB.min((sr.m as usize) - base);
    // SAFETY: `key` and `addr` have room for `base + n`.
    unsafe { seek_sub(sr, b as usize, n, key.add(base), addr.add(base)) }
}

/// # Safety
/// `s`, `key`, `addr` must be valid.
pub unsafe extern "C" fn sift_cgord_seek_get(
    s: *const SiftCGOrdSeekC,
    i: u32,
    key: *mut i64,
    addr: *mut u64,
) -> bool {
    if s.is_null() || key.is_null() || addr.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `s`.
    let sr = unsafe { &*s };
    let mut k = [0i64; SIFT_CGORD_SUB];
    let mut a = [0u64; SIFT_CGORD_SUB];
    let b = (i as usize) / SIFT_CGORD_SUB;
    let r = (i as usize) % SIFT_CGORD_SUB;
    // SAFETY: stack arrays hold `SIFT_CGORD_SUB >= r + 1`.
    if !unsafe { seek_sub(sr, b, r + 1, k.as_mut_ptr(), a.as_mut_ptr()) } {
        return false;
    }
    // SAFETY: `key` and `addr` are writable.
    unsafe {
        *key = k[r];
        *addr = a[r];
    }
    true
}
