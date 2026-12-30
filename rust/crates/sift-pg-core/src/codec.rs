use core::ffi::c_char;
use sift_codec::fsst::{FSST_ESCAPE, FSST_MAX_SYMBOLS, FSST_SLACK, FSST_SYMBOL_BYTES, FsstTable};
pub use sift_codec::fsst_c_table::{
    SiftFsst, SiftFsstBucket, index_table, load_le_bytes, longest_code, set_symbol,
    write_rust_table_to_c,
};
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsst_train(
    t: *mut SiftFsst,
    p: *const *const c_char,
    len: *const u32,
    n: u32,
    permille: *mut u32,
) {
    unsafe {
        if t.is_null() {
            return;
        }
        let mut strings: Vec<&[u8]> = Vec::with_capacity(n as usize);
        if n > 0 && !p.is_null() && !len.is_null() {
            let ptrs = sift_pg_base::guard::opt_slice(p, n as usize);
            let lens = sift_pg_base::guard::opt_slice(len, n as usize);
            for (&sp, &sl) in ptrs.iter().zip(lens.iter()) {
                if sl == 0 || sp.is_null() {
                    strings.push(&[]);
                } else {
                    strings.push(sift_pg_base::guard::opt_slice(sp.cast::<u8>(), sl as usize));
                }
            }
        }
        let (table, pm) = FsstTable::train(&strings);
        write_rust_table_to_c(&table, &mut *t);
        sift_pg_base::guard::write_opt(permille, pm);
    }
}
#[inline]
unsafe fn put_code(tbl: &SiftFsst, bytes: &[u8], i: usize, out: *mut u8, o: &mut usize) -> usize {
    let code = longest_code(tbl, load_le_bytes(&bytes[i..]), bytes.len() - i);
    unsafe {
        *out.add(*o) = code;
        if code == FSST_ESCAPE {
            *out.add(*o + 1) = bytes[i];
            *o += 2;
        } else {
            *o += 1;
        }
    }
    usize::from(tbl.len[usize::from(code)])
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsst_encode(
    t: *const SiftFsst,
    s: *const c_char,
    len: u32,
    out: *mut u8,
) -> u32 {
    unsafe {
        if t.is_null() || out.is_null() || len == 0 || s.is_null() {
            return 0;
        }
        let tbl = &*t;
        let bytes = sift_pg_base::guard::opt_slice(s.cast::<u8>(), len as usize);
        let (mut i, mut o) = (0usize, 0usize);
        while i != bytes.len() {
            i += put_code(tbl, bytes, i, out, &mut o);
        }
        o as u32
    }
}
pub unsafe extern "C" fn sift_fsst_encode_safe_prefix(
    t: *const SiftFsst,
    prefix: *const c_char,
    plen: u32,
    out: *mut u8,
    raw_len: *mut u32,
) -> u32 {
    unsafe {
        sift_pg_base::guard::write_opt(raw_len, 0);
        if t.is_null() || out.is_null() || plen == 0 || prefix.is_null() {
            return 0;
        }
        let tbl = &*t;
        let bytes = sift_pg_base::guard::opt_slice(prefix.cast::<u8>(), plen as usize);
        let n = bytes.len();
        let (mut i, mut o) = (0usize, 0usize);
        while let Some(&b) = bytes.get(i) {
            if i + usize::from(tbl.maxlen[usize::from(b)]) > n {
                break;
            }
            i += put_code(tbl, bytes, i, out, &mut o);
        }
        sift_pg_base::guard::write_opt(raw_len, i as u32);
        o as u32
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsst_encode_table(t: *const SiftFsst, out: *mut u8, cap: u32) -> u32 {
    unsafe {
        if t.is_null() || out.is_null() {
            return 0;
        }
        let tbl = &*t;
        let nsym = (tbl.nsym as usize).min(FSST_MAX_SYMBOLS);
        let Some(lens) = tbl.len.get(..nsym) else {
            return 0;
        };
        let mut raw_len = 4 + nsym;
        for &l in lens {
            raw_len += usize::from(l);
        }
        let padded = (raw_len + 7) & !7;
        if (cap as usize) < padded {
            return 0;
        }
        let buf = sift_pg_base::guard::opt_slice_mut(out, padded);
        let Some(hdr) = buf.get_mut(0..4) else {
            return 0;
        };
        hdr.copy_from_slice(&(nsym as u32).to_le_bytes());
        let Some(len_dst) = buf.get_mut(4..4 + nsym) else {
            return 0;
        };
        len_dst.copy_from_slice(lens);
        let mut at = 4 + nsym;
        for (c, &l_u8) in lens.iter().enumerate() {
            let l = usize::from(l_u8);
            let Some(src) = tbl.sym.get(c).and_then(|s| s.get(..l)) else {
                return 0;
            };
            let Some(dst) = buf.get_mut(at..at + l) else {
                return 0;
            };
            dst.copy_from_slice(src);
            at += l;
        }
        if let Some(tail) = buf.get_mut(at..padded) {
            tail.fill(0);
        }
        padded as u32
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsst_read_table(t: *mut SiftFsst, p: *const u8, avail: u32) -> u32 {
    unsafe {
        if t.is_null() || p.is_null() || avail < 4 {
            return 0;
        }
        let src = sift_pg_base::guard::opt_slice(p, avail as usize);
        let Ok((table, consumed)) = FsstTable::read_table(src) else {
            return 0;
        };
        write_rust_table_to_c(&table, &mut *t);
        consumed as u32
    }
}
#[inline]
unsafe fn decode_run(t: &SiftFsst, mut inp: *const u8, end: *const u8, outp: &mut *mut u8) -> bool {
    let mut out = *outp;
    unsafe {
        while inp != end {
            let code = usize::from(*inp);
            if inp.add(1) < end && code != usize::from(FSST_ESCAPE) && *inp.add(1) != FSST_ESCAPE {
                let next = usize::from(*inp.add(1));
                let first = usize::from(t.len[code]);
                sift_pg_base::guard::copy_opt(t.sym[code].as_ptr(), out, FSST_SYMBOL_BYTES);
                sift_pg_base::guard::copy_opt(
                    t.sym[next].as_ptr(),
                    out.add(first),
                    FSST_SYMBOL_BYTES,
                );
                out = out.add(first + usize::from(t.len[next]));
                inp = inp.add(2);
                continue;
            }
            sift_pg_base::guard::copy_opt(t.sym[code].as_ptr(), out, FSST_SYMBOL_BYTES);
            if code == usize::from(FSST_ESCAPE) {
                if inp.add(1) >= end {
                    return false;
                }
                *out |= *inp.add(1);
                inp = inp.add(2);
            } else {
                inp = inp.add(1);
            }
            out = out.add(usize::from(t.len[code]));
        }
    }
    *outp = out;
    true
}
#[inline]
unsafe fn decode_checked(
    t: &SiftFsst,
    mut inp: *const u8,
    end: *const u8,
    out_base: *mut u8,
    cap: u64,
    outp: &mut *mut u8,
) -> bool {
    let mut o = *outp;
    unsafe {
        while inp != end {
            let code = usize::from(*inp);
            let l = usize::from(t.len[code]);
            let esc = code == usize::from(FSST_ESCAPE);
            let pos = o.offset_from(out_base) as u64;
            if pos + (l as u64) + (FSST_SLACK as u64) > cap || (esc && inp.add(1) >= end) {
                return false;
            }
            sift_pg_base::guard::copy_opt(t.sym[code].as_ptr(), o, FSST_SYMBOL_BYTES);
            if esc {
                *o |= *inp.add(1);
                inp = inp.add(2);
            } else {
                inp = inp.add(1);
            }
            o = o.add(l);
        }
    }
    *outp = o;
    true
}
pub unsafe extern "C" fn sift_fsst_decode(
    t: *const SiftFsst,
    inp: *const u8,
    inlen: u32,
    out: *mut u8,
) -> u32 {
    unsafe {
        if t.is_null() || (inlen > 0 && (inp.is_null() || out.is_null())) {
            return u32::MAX;
        }
        if inlen == 0 {
            return 0;
        }
        let mut o = out;
        let ok = decode_run(&*t, inp, inp.add(inlen as usize), &mut o);
        if !ok {
            return u32::MAX;
        }
        o.offset_from(out) as u32
    }
}
pub unsafe extern "C" fn sift_fsst_decode_strs(
    t: *const SiftFsst,
    enc: *const u8,
    off: *const u32,
    n: u32,
    out: *mut u8,
    cap: u64,
    outoff: *mut u32,
) -> bool {
    unsafe {
        if t.is_null() || off.is_null() || outoff.is_null() {
            return false;
        }
        *outoff = 0;
        if n == 0 {
            return true;
        }
        if enc.is_null() || out.is_null() {
            return false;
        }
        let tbl = &*t;
        let offs = sift_pg_base::guard::opt_slice(off, n as usize + 1);
        let mut o = out;
        for i in 0..n as usize {
            let s = offs[i];
            let e = offs[i + 1];
            if e < s {
                return false;
            }
            let (inp, end, pos) = (
                enc.add(s as usize),
                enc.add(e as usize),
                o.offset_from(out) as u64,
            );
            let room = pos + 8u64 * u64::from(e - s) + (FSST_SLACK as u64) <= cap;
            let ok = if room {
                decode_run(tbl, inp, end, &mut o)
            } else {
                decode_checked(tbl, inp, end, out, cap, &mut o)
            };
            if !ok {
                return false;
            }
            *outoff.add(i + 1) = o.offset_from(out) as u32;
        }
        true
    }
}
