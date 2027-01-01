use crate::runtime::arena::{SIFT_ARENA_ALIGN, fill_arena_full, sift_util_raise};
use crate::runtime::codec::{CSiftCc, in_worker, in_worker_arena, output, strs_room, with_decoder};
use crate::runtime::shm_par::{CShmArena, CShmErr};
use core::ffi::c_char;
use core::ptr;
use sift_abi::handles::{SiftCc, ZstdDDict};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::guard::ErrorText;
use sift_pg_f2_storage::storage::codec::blob::{
    sift_rs_cc_decode_bits, sift_rs_cc_decode_strs_into, sift_rs_cc_strs_bytes,
};
use sift_pg_f2_storage::storage::codec::core::{
    RsCcHandle, sift_rs_cc_decode, sift_rs_cc_decode_sel, sift_rs_cc_filter_live, sift_rs_cc_filter_member_live,
};
use sift_pg_f2_storage::storage::codec::shred_spec::{CSiftShredSpec, ShredArena};
const SHRED_LIMIT_HINT: &str = "Reduce the number or length of shredded paths in the paths option.";
pub unsafe extern "C" fn sift_cc_open_rows_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    blob: *const u8,
    len: usize,
    verify: bool,
    nrows: u32,
    cc: *mut *mut SiftCc,
) -> bool {
    unsafe {
        sift_pg_base::zero::zero_slice(err, 1);
        let raw = (*a).alloc(core::mem::size_of::<CSiftCc>(), SIFT_ARENA_ALIGN, true).cast::<u8>();
        if raw.is_null() {
            fill_arena_full(&mut *err, &*a, core::mem::size_of::<CSiftCc>());
            return false;
        }
        let c = raw.cast::<CSiftCc>();
        let chunk = &mut *c;
        chunk.arena_owned = true;
        chunk.is_lazy = true;
        chunk.lazy_blob = blob;
        chunk.lazy_len = len;
        chunk.lazy_nrows = nrows;
        let is_valid = in_worker(&mut *err, || {
            RsCcHandle::open(
                sift_pg_base::guard::some_slice(blob, len).ok_or_else(RsCcHandle::missing)?,
                verify,
                Some(nrows),
            )
            .map(drop)
        });
        if is_valid {
            *cc = c.cast();
        }
        is_valid
    }
}
fn decode_in_worker(
    arena: &mut CShmArena,
    err: &mut CShmErr,
    chunk: Option<&CSiftCc>,
    body: impl FnOnce(&RsCcHandle) -> Result<(), sift_host::SiftError>,
) -> bool {
    in_worker_arena(arena, err, || with_decoder(chunk, body))
}
pub unsafe extern "C" fn sift_cc_decode_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const SiftCc,
    dst: *mut i64,
) -> bool {
    unsafe {
        decode_in_worker(&mut *a, &mut *err, c.cast::<CSiftCc>().as_ref(), |h| {
            sift_rs_cc_decode(h, output(sift_pg_base::view::counted_mut(dst.cast(), h.rows())))
        })
    }
}
pub unsafe extern "C" fn sift_cc_decode_head_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const SiftCc,
    w: u32,
    dst: *mut i64,
) -> bool {
    unsafe {
        decode_in_worker(&mut *a, &mut *err, c.cast::<CSiftCc>().as_ref(), |h| {
            h.decode_head(w, output(sift_pg_base::view::counted_mut(dst.cast(), h.rows().min(w as usize))))
        })
    }
}
pub unsafe extern "C" fn sift_cc_decode_u32_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const SiftCc,
    dst: *mut u32,
) -> bool {
    unsafe {
        decode_in_worker(&mut *a, &mut *err, c.cast::<CSiftCc>().as_ref(), |h| {
            h.decode_u32(output(sift_pg_base::view::counted_mut(dst.cast(), h.rows())))
        })
    }
}
pub unsafe extern "C" fn sift_cc_decode_f8_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const SiftCc,
    dst: *mut f64,
) -> bool {
    unsafe {
        decode_in_worker(&mut *a, &mut *err, c.cast::<CSiftCc>().as_ref(), |h| {
            h.decode_f8(output(sift_pg_base::view::counted_mut(dst.cast(), h.rows())))
        })
    }
}
pub unsafe extern "C" fn sift_cc_decode_sel_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const SiftCc,
    idx: *const u32,
    m: u32,
    dst: *mut i64,
) -> bool {
    unsafe {
        decode_in_worker(&mut *a, &mut *err, c.cast::<CSiftCc>().as_ref(), |h| {
            sift_rs_cc_decode_sel(
                h,
                sift_pg_base::guard::some_slice(idx, m as usize).unwrap_or_default(),
                output(sift_pg_base::view::counted_mut(dst.cast(), m as usize)),
            )
        })
    }
}
pub unsafe extern "C" fn sift_cc_get_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const SiftCc,
    row: u32,
    key: *mut i64,
) -> bool {
    unsafe {
        decode_in_worker(&mut *a, &mut *err, c.cast::<CSiftCc>().as_ref(), |h| {
            sift_pg_base::guard::write_opt(key, h.chunk.get(row)?);
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_cc_decode_off32_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const SiftCc,
    dst: *mut u32,
    fits: *mut bool,
) -> bool {
    unsafe {
        decode_in_worker(&mut *a, &mut *err, c.cast::<CSiftCc>().as_ref(), |h| {
            sift_pg_base::guard::write_opt(
                fits,
                h.decode_off32(output(sift_pg_base::view::counted_mut(dst.cast(), h.rows())))?,
            );
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_cc_filter_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const SiftCc,
    lo: i64,
    hi: i64,
    bits: *mut u64,
) -> bool {
    unsafe {
        decode_in_worker(&mut *a, &mut *err, c.cast::<CSiftCc>().as_ref(), |h| {
            sift_rs_cc_filter_live(h, lo, hi, output(sift_pg_base::view::counted_mut(bits.cast(), h.filter_words())))
        })
    }
}
pub unsafe extern "C" fn sift_cc_filter_member_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const SiftCc,
    member: *const u64,
    nmember: u32,
    bits: *mut u64,
) -> bool {
    unsafe {
        decode_in_worker(&mut *a, &mut *err, c.cast::<CSiftCc>().as_ref(), |h| {
            sift_rs_cc_filter_member_live(
                h,
                sift_pg_base::guard::some_slice(member, (nmember as usize).div_ceil(64)).unwrap_or_default(),
                nmember,
                output(sift_pg_base::view::counted_mut(bits.cast(), h.filter_words())),
            )
        })
    }
}
pub unsafe extern "C" fn sift_cc_sum_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const SiftCc,
    bits: *const u64,
    sum: *mut i64,
    count: *mut u64,
) -> bool {
    unsafe {
        decode_in_worker(&mut *a, &mut *err, c.cast::<CSiftCc>().as_ref(), |h| {
            let (n, total) =
                h.chunk.sum(sift_pg_base::guard::some_slice(bits, h.rows().div_ceil(64)).filter(|v| !v.is_empty()))?;
            sift_pg_base::guard::write_opt(sum, total);
            sift_pg_base::guard::write_opt(count, n);
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_cc_decode_strs_dict_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    blob: *const u8,
    len: usize,
    n: u32,
    min_n: u32,
    min_bytes: usize,
    off: *mut *mut u32,
    bytes: *mut *mut c_char,
    ddict: *const ZstdDDict,
) -> bool {
    unsafe {
        let mut total = 0u32;
        if !in_worker(&mut *err, || {
            sift_rs_cc_strs_bytes(sift_pg_base::guard::some_slice(blob, len).ok_or_else(RsCcHandle::missing)?, n)
                .map(|size| total = size)
        }) {
            return false;
        }
        let (obytes, bcap) = strs_room(total, n, min_n, min_bytes);
        let op = (*a).alloc(obytes, SIFT_ARENA_ALIGN, false).cast::<u8>();
        if op.is_null() {
            fill_arena_full(&mut *err, &*a, obytes);
            return false;
        }
        let bp = (*a).alloc(bcap, SIFT_ARENA_ALIGN, false).cast::<u8>();
        if bp.is_null() {
            fill_arena_full(&mut *err, &*a, bcap);
            return false;
        }
        let o = op.cast::<u32>();
        let b = bp.cast::<c_char>();
        if !in_worker(&mut *err, || {
            sift_rs_cc_decode_strs_into(
                sift_pg_base::guard::some_slice(blob, len).ok_or_else(RsCcHandle::missing)?,
                n,
                ddict.as_ref(),
                output(sift_pg_base::view::counted_mut(o.cast(), n as usize + 1)),
                output(sift_pg_base::view::counted_mut(b.cast(), bcap)),
            )
        }) {
            return false;
        }
        *off = o;
        *bytes = b;
    }
    true
}
pub unsafe extern "C" fn sift_cc_decode_bits_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    blob: *const u8,
    len: usize,
    nbits: u32,
    words: *mut u64,
) -> bool {
    unsafe {
        in_worker_arena(&mut *a, &mut *err, || {
            sift_rs_cc_decode_bits(
                sift_pg_base::guard::some_slice(blob, len).ok_or_else(RsCcHandle::missing)?,
                nbits,
                output(sift_pg_base::view::counted_mut(words.cast(), (nbits as usize).div_ceil(64))),
            )
        })
    }
}
pub unsafe extern "C" fn sift_shred_spec_parse(text: *const c_char) -> *mut CSiftShredSpec {
    unsafe {
        let mut spec = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = sift_pg_base::guard::run_ffi(&mut eb, || {
            spec = ShredArena::current().parse(sift_pg_base::guard::opt_cstr_bytes(text), false)?;
            Ok(())
        });
        if !st.is_ok() {
            if eb.text_bytes()[0].is_empty() {
                eb.set_msg(b"invalid sift shred paths\0");
            }
            let mapped = match st {
                SiftStatus::ErrSyntax | SiftStatus::ErrHostPropagate => st,
                SiftStatus::ErrLimit => {
                    if eb.text_bytes()[2].is_empty() {
                        eb.set_hint(SHRED_LIMIT_HINT.as_bytes());
                    }
                    SiftStatus::ErrLimit
                }
                _ => {
                    eb.set_detail(&[]);
                    eb.set_hint(&[]);
                    SiftStatus::ErrInvalidParam
                }
            };
            eb.status = mapped as u32;
            sift_util_raise(ptr::null_mut(), mapped, &eb);
        }
        spec
    }
}
