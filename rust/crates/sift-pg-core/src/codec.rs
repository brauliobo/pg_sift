use core::ffi::c_char;
use sift_codec::fsst::{FSST_ESCAPE, FSST_SLACK, FSST_SYMBOL_BYTES, FsstTable};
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
        let out_sl = sift_pg_base::guard::opt_slice_mut(out, len as usize * 2);
        encode(tbl, bytes, false, |i, b| out_sl[i] = b).1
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
        let out_sl = sift_pg_base::guard::opt_slice_mut(out, plen as usize * 2);
        let (consumed, written) = encode(tbl, bytes, true, |i, b| out_sl[i] = b);
        sift_pg_base::guard::write_opt(raw_len, consumed);
        written
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsst_encode_table(t: *const SiftFsst, out: *mut u8, cap: u32) -> u32 {
    unsafe {
        let Some(tbl) = t.as_ref() else {
            return 0;
        };
        sift_codec::fsst_c_table::encode_c_table(tbl, sift_pg_base::guard::opt_slice_mut(out, cap as usize)) as u32
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsst_read_table(t: *mut SiftFsst, p: *const u8, avail: u32) -> u32 {
    unsafe {
        if t.is_null() || p.is_null() || avail < 4 {
            return 0;
        }
        let src = sift_pg_base::guard::opt_slice(p, avail as usize);
        let Some((table, consumed)) = FsstTable::try_read_table(src) else {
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
        let outoff_sl = sift_pg_base::guard::opt_slice_mut(outoff, n as usize + 1);
        let out_sl = sift_pg_base::guard::opt_slice_mut(out, cap as usize);
        let mut o = 0usize;
        for i in 0..n as usize {
            let (s, e) = (offs[i], offs[i + 1]);
            if e < s {
                return false;
            }
            let bytes = &crate::guard::opt_slice(enc, e as usize)[s as usize..e as usize];
            let remaining = cap - o as u64;
            let checked = (8 * u64::from(e - s) + FSST_SLACK as u64 > remaining).then_some(remaining);
            let Some(next) = decode_run(tbl, bytes, checked, |i, sym| {
                out_sl[o + i..o + i + FSST_SYMBOL_BYTES].copy_from_slice(&sym);
            }) else {
                return false;
            };
            o += next;
            outoff_sl[i + 1] = o as u32;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ref_safe_prefix(t: &SiftFsst, s: &[u8]) -> (Vec<u8>, u32) {
        let mut out = Vec::new();
        let mut i = 0usize;
        while i < s.len() && i + usize::from(t.maxlen[usize::from(s[i])]) <= s.len() {
            let mut best: Option<(u8, usize)> = None;
            for c in 0..t.nsym as usize {
                let sym = &t.sym[c][..usize::from(t.len[c])];
                if s[i..].starts_with(sym) && best.is_none_or(|(_, blen)| sym.len() > blen) {
                    best = Some((c as u8, sym.len()));
                }
            }
            if let Some((code, len)) = best {
                out.push(code);
                i += len;
            } else {
                out.push(FSST_ESCAPE);
                out.push(s[i]);
                i += 1;
            }
        }
        (out, i as u32)
    }

    #[test]
    fn encode_safe_prefix_matches_reference() {
        let mut t = SiftFsst { nsym: 4, ..SiftFsst::default() };
        set_symbol(&mut t, 0, b"a");
        set_symbol(&mut t, 1, b"ab");
        set_symbol(&mut t, 2, b"abcd");
        set_symbol(&mut t, 3, b"bc");
        index_table(&mut t);

        for input in [b"".as_slice(), b"a", b"ab", b"abc", b"abcd", b"abcdef", b"zabcdx", b"ab\0cd\xff"] {
            let mut got = Vec::new();
            let (raw, written) = encode(&t, input, true, |_, b| got.push(b));
            let (want, want_raw) = ref_safe_prefix(&t, input);
            assert_eq!(written as usize, got.len());
            assert_eq!((got, raw), (want, want_raw), "input {input:?}");
        }
    }
}
