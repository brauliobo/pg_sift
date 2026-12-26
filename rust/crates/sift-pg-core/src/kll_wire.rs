//! C-ABI FFI exports for KLL quantile queries, `KLL1` wire encoding/decoding,
//! `SEC_KLL` (`KLS1`) sections, and `sketches = '...'` option parsing.

use core::ffi::c_char;
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_sketches::kll::{
    KLL_MAGIC, KLL_MAX_LEVELS, KLL_VERSION, KLL_WIRE_HDR_LEN, Kll, KllSecInput, KllSpecCol,
    sec_build, sec_check, sec_find,
};

use crate::kll::{SiftKll, SiftKllSecIn, SiftKllSpecCol, kll_alloc_in, kll_total_cap};

const KLL_CRC32C_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut b = 0;
        while b < 8 {
            c = (c >> 1) ^ (0x82F6_3B78u32 & 0u32.wrapping_sub(c & 1));
            b += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

#[inline]
const fn kll_align8(n: u32) -> u32 {
    (n + 7) & !7
}

fn kll_crc32c_with_hole(data: &[u8], hdr: usize, crc_off: usize) -> u32 {
    let mut crc = !0u32;
    for &b in &data[..crc_off] {
        crc = (crc >> 8) ^ KLL_CRC32C_TABLE[((crc as u8) ^ b) as usize];
    }
    for _ in 0..4 {
        crc = (crc >> 8) ^ KLL_CRC32C_TABLE[(crc as u8) as usize];
    }
    for &b in &data[crc_off + 4..hdr] {
        crc = (crc >> 8) ^ KLL_CRC32C_TABLE[((crc as u8) ^ b) as usize];
    }
    for &b in &data[hdr..] {
        crc = (crc >> 8) ^ KLL_CRC32C_TABLE[((crc as u8) ^ b) as usize];
    }
    !crc
}

unsafe fn kll_encode_slice(s: &SiftKll, out: &mut [u8]) -> u32 {
    let nlevels = usize::from(s.nlevels);
    let nitems = s.lvl[nlevels] - s.lvl[0];
    let pre = KLL_WIRE_HDR_LEN + kll_align8(2 * nlevels as u32) as usize;
    let len = pre + 8 * (nitems as usize);
    if out.len() < len {
        return 0;
    }
    let buf = &mut out[..len];
    buf.fill(0);
    buf[0..4].copy_from_slice(&KLL_MAGIC.to_le_bytes());
    buf[4..6].copy_from_slice(&s.k.to_le_bytes());
    buf[6] = KLL_VERSION;
    buf[7] = s.nlevels;
    buf[8..16].copy_from_slice(&s.n.to_le_bytes());
    let min_bits = if s.n != 0 { s.min.to_bits() } else { 0 };
    let max_bits = if s.n != 0 { s.max.to_bits() } else { 0 };
    buf[16..24].copy_from_slice(&min_bits.to_le_bytes());
    buf[24..32].copy_from_slice(&max_bits.to_le_bytes());
    buf[32..40].copy_from_slice(&s.rng.to_le_bytes());
    buf[40..48].copy_from_slice(&s.flips.to_le_bytes());
    buf[48..52].copy_from_slice(&nitems.to_le_bytes());

    let mut item_off = pre;
    for h in 0..nlevels {
        let lo = s.lvl[h] as usize;
        let c = (s.lvl[h + 1] - s.lvl[h]) as usize;
        let cnt_off = KLL_WIRE_HDR_LEN + 2 * h;
        buf[cnt_off..cnt_off + 2].copy_from_slice(&(c as u16).to_le_bytes());
        if c == 0 {
            continue;
        }
        // SAFETY: `s.items[lo..lo+c]` is valid for readable doubles.
        let lvl_slice = unsafe { slice::from_raw_parts(s.items.add(lo), c) };
        if h == 0 && !s.l0_sorted && c > 1 {
            let mut sorted = lvl_slice.to_vec();
            sorted.sort_unstable_by(f64::total_cmp);
            for &v in &sorted {
                buf[item_off..item_off + 8].copy_from_slice(&v.to_bits().to_le_bytes());
                item_off += 8;
            }
        } else {
            for &v in lvl_slice {
                buf[item_off..item_off + 8].copy_from_slice(&v.to_bits().to_le_bytes());
                item_off += 8;
            }
        }
    }
    let crc = kll_crc32c_with_hole(buf, KLL_WIRE_HDR_LEN, 52);
    buf[52..56].copy_from_slice(&crc.to_le_bytes());
    len as u32
}

unsafe fn kll_to_rust(s: &SiftKll) -> Option<Kll> {
    // SAFETY: `s` is a valid initialized `SiftKll`.
    let wlen = unsafe { sift_kll_wire_size(s) } as usize;
    let mut buf = vec![0u8; wlen];
    // SAFETY: `s` is a valid initialized `SiftKll`.
    let written = unsafe { kll_encode_slice(s, &mut buf) } as usize;
    if written != wlen {
        return None;
    }
    Kll::decode(&buf).ok()
}

/// # Safety
/// `s` must be initialized; `ps` and `out` must hold `np` doubles when `np > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kll_quantiles(
    s: *const SiftKll,
    ps: *const f64,
    np: u32,
    out: *mut f64,
) -> bool {
    if s.is_null() || (np > 0 && (ps.is_null() || out.is_null())) {
        return false;
    }
    let ps_slice = if np == 0 {
        &[][..]
    } else {
        // SAFETY: `ps` holds `np` readable f64s when `np > 0`.
        unsafe { slice::from_raw_parts(ps, np as usize) }
    };
    // SAFETY: caller guarantees valid initialized `s`.
    let Some(kll) = (unsafe { kll_to_rust(&*s) }) else {
        return false;
    };
    let Ok(res) = kll.quantiles(ps_slice) else {
        return false;
    };
    if np > 0 {
        // SAFETY: `out` holds `np` writable f64s.
        unsafe { slice::from_raw_parts_mut(out, np as usize) }.copy_from_slice(&res);
    }
    true
}

/// # Safety
/// `s` must point to an initialized `SiftKll`.
pub unsafe extern "C" fn sift_kll_wire_size(s: *const SiftKll) -> u32 {
    if s.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid initialized `s`.
    let sk = unsafe { &*s };
    let nitems = sk.lvl[usize::from(sk.nlevels)] - sk.lvl[0];
    KLL_WIRE_HDR_LEN as u32 + kll_align8(2 * u32::from(sk.nlevels)) + 8 * nitems
}

/// # Safety
/// `s` must be initialized; `out` must hold `cap` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kll_encode(s: *const SiftKll, out: *mut u8, cap: u32) -> u32 {
    if s.is_null() || out.is_null() {
        return 0;
    }
    // SAFETY: `out` is valid for `cap` writable bytes; `s` is initialized.
    unsafe { kll_encode_slice(&*s, slice::from_raw_parts_mut(out, cap as usize)) }
}

/// # Safety
/// `blob` must be valid for `len` readable bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kll_check(blob: *const u8, len: u32) -> bool {
    if blob.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `blob` is valid for `len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(blob, len as usize) };
    Kll::check_blob(bytes).is_ok()
}

/// # Safety
/// `s` must point to writable `SiftKll` storage; `blob` must be valid for `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kll_decode(
    s: *mut SiftKll,
    blob: *const u8,
    len: u32,
    cxt: *mut HostMemCtx,
) -> bool {
    if s.is_null() || blob.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `blob` is valid for `len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(blob, len as usize) };
    if Kll::check_blob(bytes).is_err() {
        return false;
    }
    let k = u16::from_le_bytes([bytes[4], bytes[5]]);
    let nlevels = usize::from(bytes[7]);
    let n = crate::guard::read_le_u64(bytes, 8);
    let min = f64::from_bits(crate::guard::read_le_u64(bytes, 16));
    let max = f64::from_bits(crate::guard::read_le_u64(bytes, 24));
    let rng = crate::guard::read_le_u64(bytes, 32);
    let flips = crate::guard::read_le_u64(bytes, 40);
    let nitems = u32::from_le_bytes([bytes[48], bytes[49], bytes[50], bytes[51]]);
    let pre = KLL_WIRE_HDR_LEN + kll_align8(2 * nlevels as u32) as usize;
    let cap = nitems + 32;
    let alloc_bytes = (cap as usize) * core::mem::size_of::<f64>();
    // SAFETY: allocates `cap` doubles in `cxt`.
    let items = unsafe { kll_alloc_in(cxt, alloc_bytes, 8).cast::<f64>() };
    if items.is_null() {
        return false;
    }

    let mut lvl = [0u32; KLL_MAX_LEVELS + 1];
    let mut pos = cap - nitems;
    let mut off = pre;
    for (l, slot) in lvl.iter_mut().enumerate().take(nlevels) {
        let cnt_off = KLL_WIRE_HDR_LEN + 2 * l;
        let c = usize::from(u16::from_le_bytes([bytes[cnt_off], bytes[cnt_off + 1]]));
        *slot = pos;
        for _ in 0..c {
            let bits = crate::guard::read_le_u64(bytes, off);
            // SAFETY: `pos < cap` because `sum(c) == nitems` and `pos` starts at `cap - nitems`.
            unsafe { *items.add(pos as usize) = f64::from_bits(bits) };
            pos += 1;
            off += 8;
        }
    }
    lvl[nlevels] = pos;

    // SAFETY: `s` is valid writable `SiftKll` storage.
    unsafe {
        ptr::write(
            s,
            SiftKll {
                cxt,
                k,
                nlevels: nlevels as u8,
                l0_sorted: true,
                n,
                min,
                max,
                rng,
                flips,
                cap,
                tcap: kll_total_cap(u32::from(k), nlevels),
                tmp_cap: 0,
                tmp: ptr::null_mut(),
                lvl,
                items,
            },
        );
    }
    true
}

/// # Safety
/// `input` must point to `n` valid `SiftKllSecIn` entries; `len` must be valid writable storage.
pub unsafe extern "C" fn sift_kll_sec_build(
    input: *const SiftKllSecIn,
    n: u32,
    cxt: *mut HostMemCtx,
    len: *mut u32,
) -> *mut u8 {
    if n == 0 || input.is_null() || len.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees `input` has `n` valid entries.
    let raw_in = unsafe { slice::from_raw_parts(input, n as usize) };
    let mut owned = Vec::with_capacity(raw_in.len());
    for entry in raw_in {
        if entry.sketch.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: `entry.sketch` points to a valid initialized `SiftKll`.
        let Some(kll) = (unsafe { kll_to_rust(&*entry.sketch) }) else {
            return ptr::null_mut();
        };
        owned.push((entry.col, entry.granule, kll));
    }
    let sec_inputs: Vec<KllSecInput<'_>> = owned
        .iter()
        .map(|(col, granule, sketch)| KllSecInput {
            col: *col,
            granule: *granule,
            sketch,
        })
        .collect();
    let Ok(sec) = sec_build(&sec_inputs) else {
        return ptr::null_mut();
    };
    // SAFETY: allocates output section in `cxt` (caller owns and frees via `pfree`/context reset).
    let out = unsafe { kll_alloc_in(cxt, sec.len(), 8).cast::<u8>() };
    if out.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `out` has `sec.len()` writable bytes; `len` is valid writable u32.
    unsafe {
        ptr::copy_nonoverlapping(sec.as_ptr(), out, sec.len());
        *len = sec.len() as u32;
    }
    out
}

/// # Safety
/// `sec` must be valid for `len` readable bytes when `len > 0`.
pub unsafe extern "C" fn sift_kll_sec_check(sec: *const u8, len: u32) -> bool {
    if sec.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `sec` is valid for `len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(sec, len as usize) };
    sec_check(bytes).is_ok()
}

/// # Safety
/// `sec` must be valid for `len` bytes; `blob`, `bloblen`, `n` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kll_sec_find(
    sec: *const u8,
    len: u32,
    col: u16,
    granule: u32,
    blob: *mut *const u8,
    bloblen: *mut u32,
    n: *mut u64,
) -> bool {
    if sec.is_null() || blob.is_null() || bloblen.is_null() || n.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `sec` is valid for `len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(sec, len as usize) };
    let Ok(Some(entry)) = sec_find(bytes, col, granule) else {
        return false;
    };
    // SAFETY: `entry.blob` borrows from `bytes`; output pointers are valid.
    unsafe {
        *blob = entry.blob.as_ptr();
        *bloblen = entry.blob.len() as u32;
        *n = entry.n;
    }
    true
}

/// # Safety
/// `c` must be valid; `c->name` valid for `c->len` bytes; `name` must be a NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kll_spec_col_is(
    c: *const SiftKllSpecCol,
    name: *const c_char,
) -> bool {
    if c.is_null() || name.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `c` is valid and `c.name` is valid for `c.len` bytes.
    let col = unsafe { &*c };
    let raw_bytes = if col.len == 0 {
        &[][..]
    } else if col.name.is_null() {
        return false;
    } else {
        // SAFETY: `col.name` is valid for `col.len` bytes.
        unsafe { slice::from_raw_parts(col.name.cast::<u8>(), col.len as usize) }
    };
    // SAFETY: caller guarantees `name` is NUL-terminated.
    let target_bytes = unsafe { core::ffi::CStr::from_ptr(name).to_bytes() };
    if let (Ok(raw_str), Ok(target_str)) = (
        core::str::from_utf8(raw_bytes),
        core::str::from_utf8(target_bytes),
    ) {
        let spec = KllSpecCol {
            raw_name: raw_str,
            k: col.k,
            is_kll: col.kll,
            quoted: col.quoted,
        };
        return spec.matches_name(target_str);
    }
    let (mut i, mut j) = (0usize, 0usize);
    while i < raw_bytes.len() && j < target_bytes.len() {
        if raw_bytes[i] != target_bytes[j] {
            return false;
        }
        i += if col.quoted && raw_bytes[i] == b'"' {
            2
        } else {
            1
        };
        j += 1;
    }
    i == raw_bytes.len() && j == target_bytes.len()
}

fn kll_spec_err_cstr(msg: &str) -> *const c_char {
    match msg {
        "a column takes only the parameter k, as name(k=200)" => {
            c"a column takes only the parameter k, as name(k=200)".as_ptr()
        }
        "k must be a number, as name(k=200)" => c"k must be a number, as name(k=200)".as_ptr(),
        "k must be between 64 and 1024" => c"k must be between 64 and 1024".as_ptr(),
        "expected hll(...) or kll(...)" => c"expected hll(...) or kll(...)".as_ptr(),
        "a sketch is hll(...) or kll(...)" => c"a sketch is hll(...) or kll(...)".as_ptr(),
        "a sketch kind is followed by its columns in parentheses" => {
            c"a sketch kind is followed by its columns in parentheses".as_ptr()
        }
        "a quoted column name is not closed or is empty" => {
            c"a quoted column name is not closed or is empty".as_ptr()
        }
        "expected a column name" => c"expected a column name".as_ptr(),
        "a column is listed once in kll(...)" => c"a column is listed once in kll(...)".as_ptr(),
        "a column is listed once in hll(...)" => c"a column is listed once in hll(...)".as_ptr(),
        "sketches names too many columns" => c"sketches names too many columns".as_ptr(),
        "sketches names too many kll columns" => c"sketches names too many kll columns".as_ptr(),
        "a column list ends with a closing parenthesis" => {
            c"a column list ends with a closing parenthesis".as_ptr()
        }
        "sketches are separated by a semicolon" => {
            c"sketches are separated by a semicolon".as_ptr()
        }
        _ => c"invalid sketches option".as_ptr(),
    }
}

/// # Safety
/// `opt` must be a NUL-terminated C string; `n` must be valid writable storage;
/// if `cols` is non-null, it must have space for `cap` `SiftKllSpecCol` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kll_spec_parse(
    opt: *const c_char,
    cols: *mut SiftKllSpecCol,
    cap: u32,
    n: *mut u32,
) -> *const c_char {
    if opt.is_null() || n.is_null() {
        return c"expected hll(...) or kll(...)".as_ptr();
    }
    // SAFETY: `n` is valid writable u32.
    unsafe { *n = 0 };
    // SAFETY: caller guarantees `opt` is a NUL-terminated C string.
    let cstr = unsafe { core::ffi::CStr::from_ptr(opt) };
    let Ok(opt_str) = cstr.to_str() else {
        return c"expected hll(...) or kll(...)".as_ptr();
    };
    let enforce_cap = cols.is_null();
    match KllSpecCol::parse_spec(opt_str, enforce_cap) {
        Ok(parsed) => {
            let base = opt_str.as_ptr() as usize;
            if !cols.is_null() {
                let store = parsed.len().min(cap as usize);
                for (i, item) in parsed.iter().take(store).enumerate() {
                    let off = item.raw_name.as_ptr() as usize - base;
                    // SAFETY: `cols` has space for `cap >= store` entries; `opt.add(off)` points inside `opt`.
                    unsafe {
                        ptr::write(
                            cols.add(i),
                            SiftKllSpecCol {
                                name: opt.add(off),
                                len: item.raw_name.len() as u32,
                                k: item.k,
                                kll: item.is_kll,
                                quoted: item.quoted,
                            },
                        );
                    }
                }
            }
            // SAFETY: `n` is valid writable u32.
            unsafe { *n = parsed.len() as u32 };
            ptr::null()
        }
        Err(err) => {
            let mut eb = SiftErrBuf::zeroed();
            err.write_to_buf(&mut eb);
            kll_spec_err_cstr(eb.msg_str())
        }
    }
}
