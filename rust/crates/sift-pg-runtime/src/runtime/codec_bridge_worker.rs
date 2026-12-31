use crate::runtime::arena::{
    SIFT_ARENA_ALIGN, arena_bump, arena_bump_zero, copy_cbytes, fill_arena_full, sift_util_raise,
};
use crate::runtime::codec::{CSiftCc, decoder, in_worker, in_worker_arena, strs_room};
use crate::runtime::shm_par::{CShmArena, CShmErr};
use core::ffi::c_char;
use core::ptr;
use sift_abi::handles::{SiftCc, ZstdDDict};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::codec::blob::{
    sift_rs_cc_decode_bits, sift_rs_cc_decode_strs_into, sift_rs_cc_strs_bytes,
};
use sift_pg_f2_storage::storage::codec::core::{
    RsCcHandle, sift_rs_cc_decode, sift_rs_cc_decode_sel, sift_rs_cc_filter_live, sift_rs_cc_filter_member_live,
};
use sift_pg_f2_storage::storage::codec::shred_spec::{CSiftShredSpec, sift_rs_shred_spec_parse};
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
        let raw = arena_bump_zero(a, core::mem::size_of::<CSiftCc>(), SIFT_ARENA_ALIGN);
        if raw.is_null() {
            fill_arena_full(err, &*a, core::mem::size_of::<CSiftCc>());
            return false;
        }
        let c = raw.cast::<CSiftCc>();
        let chunk = &mut *c;
        chunk.arena_owned = true;
        chunk.is_lazy = true;
        chunk.lazy_blob = blob;
        chunk.lazy_len = len;
        chunk.lazy_nrows = nrows;
        let is_valid = in_worker(&mut *err, || RsCcHandle::open(blob, len, verify, Some(nrows)).map(drop));
        if is_valid {
            *cc = c.cast();
        }
        is_valid
    }
}
pub unsafe extern "C" fn sift_cc_decode_a(
    a: *mut CShmArena,
    err: *mut CShmErr,
    c: *const SiftCc,
    dst: *mut i64,
) -> bool {
    unsafe {
        in_worker_arena(&mut *a, &mut *err, || {
            let opened = decoder(c.cast::<CSiftCc>().as_ref())?;
            let h = &*opened;
            sift_rs_cc_decode(ptr::from_ref(h).cast(), dst)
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
        in_worker_arena(&mut *a, &mut *err, || {
            let opened = decoder(c.cast::<CSiftCc>().as_ref())?;
            let h = &*opened;
            h.decode_head(w, dst)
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
        in_worker_arena(&mut *a, &mut *err, || {
            let opened = decoder(c.cast::<CSiftCc>().as_ref())?;
            let h = &*opened;
            h.decode_u32(dst)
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
        in_worker_arena(&mut *a, &mut *err, || {
            let opened = decoder(c.cast::<CSiftCc>().as_ref())?;
            let h = &*opened;
            h.decode_f8(dst)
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
        in_worker_arena(&mut *a, &mut *err, || {
            let opened = decoder(c.cast::<CSiftCc>().as_ref())?;
            let h = &*opened;
            sift_rs_cc_decode_sel(ptr::from_ref(h).cast(), idx, m, dst)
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
        in_worker_arena(&mut *a, &mut *err, || {
            let opened = decoder(c.cast::<CSiftCc>().as_ref())?;
            let h = &*opened;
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
        in_worker_arena(&mut *a, &mut *err, || {
            let opened = decoder(c.cast::<CSiftCc>().as_ref())?;
            let h = &*opened;
            sift_pg_base::guard::write_opt(fits, h.decode_off32(dst)?);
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
        in_worker_arena(&mut *a, &mut *err, || {
            let opened = decoder(c.cast::<CSiftCc>().as_ref())?;
            let h = &*opened;
            sift_rs_cc_filter_live(ptr::from_ref(h).cast(), lo, hi, ptr::null(), bits)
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
        in_worker_arena(&mut *a, &mut *err, || {
            let opened = decoder(c.cast::<CSiftCc>().as_ref())?;
            let h = &*opened;
            sift_rs_cc_filter_member_live(ptr::from_ref(h).cast(), member, nmember, ptr::null(), bits)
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
        in_worker_arena(&mut *a, &mut *err, || {
            let opened = decoder(c.cast::<CSiftCc>().as_ref())?;
            let h = &*opened;
            let (n, total) = h.sum(bits)?;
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
        if !in_worker(&mut *err, || sift_rs_cc_strs_bytes(blob, len, n, &mut total)) {
            return false;
        }
        let (obytes, bcap) = strs_room(total, n, min_n, min_bytes);
        let op = arena_bump(a, obytes, SIFT_ARENA_ALIGN);
        if op.is_null() {
            fill_arena_full(err, &*a, obytes);
            return false;
        }
        let bp = arena_bump(a, bcap, SIFT_ARENA_ALIGN);
        if bp.is_null() {
            fill_arena_full(err, &*a, bcap);
            return false;
        }
        let o = op.cast::<u32>();
        let b = bp.cast::<c_char>();
        if !in_worker(&mut *err, || sift_rs_cc_decode_strs_into(blob, len, n, ddict, o, b, bcap)) {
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
    unsafe { in_worker_arena(&mut *a, &mut *err, || sift_rs_cc_decode_bits(blob, len, nbits, words)) }
}
unsafe fn shred_spec_parse_common(text: *const c_char, one_level: bool) -> *mut CSiftShredSpec {
    unsafe {
        let mut spec = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = sift_rs_shred_spec_parse(text, one_level, &mut spec, &mut eb);
        if !st.is_ok() {
            if eb.msg[0] == 0 {
                eb.msg_len = copy_cbytes(&mut eb.msg, b"invalid sift shred paths\0");
            }
            let mapped = match st {
                SiftStatus::ErrSyntax | SiftStatus::ErrHostPropagate => st,
                SiftStatus::ErrLimit => {
                    if eb.hint[0] == 0 {
                        eb.hint_len = copy_cbytes(&mut eb.hint, SHRED_LIMIT_HINT.as_bytes());
                    }
                    SiftStatus::ErrLimit
                }
                _ => {
                    eb.detail[0] = 0;
                    eb.detail_len = 0;
                    eb.hint[0] = 0;
                    eb.hint_len = 0;
                    SiftStatus::ErrInvalidParam
                }
            };
            eb.status = mapped as u32;
            sift_util_raise(ptr::null_mut(), mapped, &eb);
        }
        spec
    }
}
pub unsafe extern "C" fn sift_shred_spec_parse(text: *const c_char) -> *mut CSiftShredSpec {
    unsafe { shred_spec_parse_common(text, false) }
}
