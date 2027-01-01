use core::ffi::c_char;
use sift_codec::fsst::{FSST_ESCAPE, FSST_MAX_SYMBOLS, FSST_SLACK, FSST_SYMBOL_BYTES, FsstTable};
pub use sift_codec::fsst_c_table::{
    SiftFsst, SiftFsstBucket, index_table, load_le_bytes, longest_code, set_symbol, write_rust_table_to_c,
};
pub fn train_fsst(t: &mut SiftFsst, strings: &[&[u8]]) -> u32 {
    let (table, pm) = FsstTable::train(strings);
    write_rust_table_to_c(&table, t);
    pm
}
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
        let pm = train_fsst(&mut *t, &strings);
        sift_pg_base::guard::write_opt(permille, pm);
    }
}
#[inline]
fn encode(tbl: &SiftFsst, bytes: &[u8], prefix: bool, mut write: impl FnMut(usize, u8)) -> (u32, u32) {
    let (mut i, mut o) = (0, 0);
    while let Some(&b) = bytes.get(i) {
        if prefix && i + usize::from(tbl.maxlen[usize::from(b)]) > bytes.len() {
            break;
        }
        let code = longest_code(tbl, load_le_bytes(&bytes[i..]), bytes.len() - i);
        write(o, code);
        o += 1;
        if code == FSST_ESCAPE {
            write(o, b);
            o += 1;
        }
        i += usize::from(tbl.len[usize::from(code)]);
    }
    (i as u32, o as u32)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsst_encode(t: *const SiftFsst, s: *const c_char, len: u32, out: *mut u8) -> u32 {
    unsafe {
        if t.is_null() || out.is_null() || len == 0 || s.is_null() {
            return 0;
        }
        let tbl = &*t;
        let bytes = sift_pg_base::guard::opt_slice(s.cast::<u8>(), len as usize);
        encode(tbl, bytes, false, |i, b| out.add(i).write(b)).1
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
        let (consumed, written) = encode(tbl, bytes, true, |i, b| out.add(i).write(b));
        sift_pg_base::guard::write_opt(raw_len, consumed);
        written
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
fn decode_run(
    t: &SiftFsst,
    mut bytes: &[u8],
    mut room: Option<u64>,
    mut emit: impl FnMut(usize, [u8; FSST_SYMBOL_BYTES]),
) -> Option<usize> {
    let mut dst = 0;
    while let Some((&byte, rest)) = bytes.split_first() {
        let code = usize::from(byte);
        let len = usize::from(t.len[code]);
        if let Some(left) = &mut room {
            if *left < (len + FSST_SLACK) as u64 {
                return None;
            }
            *left -= len as u64;
        }
        let mut symbol = t.sym[code];
        if byte == FSST_ESCAPE {
            let (&escaped, tail) = rest.split_first()?;
            symbol[0] |= escaped;
            bytes = tail;
        } else if room.is_none()
            && let Some((&next, tail)) = rest.split_first()
            && next != FSST_ESCAPE
        {
            let next = usize::from(next);
            emit(dst, symbol);
            dst += len;
            emit(dst, t.sym[next]);
            dst += usize::from(t.len[next]);
            bytes = tail;
            continue;
        } else {
            bytes = rest;
        }
        emit(dst, symbol);
        dst += len;
    }
    Some(dst)
}
pub unsafe extern "C" fn sift_fsst_decode(t: *const SiftFsst, inp: *const u8, inlen: u32, out: *mut u8) -> u32 {
    unsafe {
        if t.is_null() || (inlen > 0 && (inp.is_null() || out.is_null())) {
            return u32::MAX;
        }
        if inlen == 0 {
            return 0;
        }
        let bytes = crate::guard::opt_slice(inp, inlen as usize);
        decode_run(&*t, bytes, None, |i, sym| out.add(i).cast::<[u8; FSST_SYMBOL_BYTES]>().write(sym))
            .map_or(u32::MAX, |n| n as u32)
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
        let mut o = 0usize;
        for i in 0..n as usize {
            let s = offs[i];
            let e = offs[i + 1];
            if e < s {
                return false;
            }
            let bytes = crate::guard::opt_slice(enc.add(s as usize), (e - s) as usize);
            let remaining = cap - o as u64;
            let checked = (8 * u64::from(e - s) + FSST_SLACK as u64 > remaining).then_some(remaining);
            let Some(next) =
                decode_run(tbl, bytes, checked, |i, sym| out.add(o + i).cast::<[u8; FSST_SYMBOL_BYTES]>().write(sym))
            else {
                return false;
            };
            o += next;
            outoff.add(i + 1).write(o as u32);
        }
        true
    }
}
