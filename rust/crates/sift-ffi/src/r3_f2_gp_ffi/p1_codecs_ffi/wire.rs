//! Serialization, deserialization, free, and lookup for `SiftBuildSharedCodecs`
//! (from `src/col/f2/build/p1_codecs.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_l0::p1_observe::dict_hash_lookup;
use sift_host::SiftError;

use crate::c_host::sift_host_hash_bytes;
use crate::codec_policy::SiftCcPolicy;
use crate::f2d_storage_ffi::abi::{CColPromo, CPartBuf};
use crate::f2d_storage_ffi::granule_abi::{CStringInfoData, SIFT_FSST_SIZE, sift_fsst_read_table};
use crate::f2d_storage_ffi::granule_abi::{
    SIFT_DICT_KIND_FSST, SIFT_DICT_KIND_STR, SIFT_DICT_KIND_ZSTD, sift_f2d_gran_part_buf_pad8,
    sift_f2d_gran_part_buf_zero,
};
use crate::flip3_f2_storage::codec_blob_ffi::sift_rs_cc_encode_strs;
use crate::flip3_f2_storage::codec_ffi::sift_rs_cc_buf_free;
use crate::r3_f2_gp_ffi::granule_abi::{
    CR3DictEnc, sift_r3_mcxt_current, sift_r3_mcxt_switch, sift_r3_part_buf_append,
};
use crate::r3_f2_gp_ffi::granule_enc_ffi::cc_policy_tier_impl;
use crate::r3_f2_gp_ffi::granule_enc_ffi::{sb_append, sb_append_raw, sb_init};
use crate::r3_f2_gp_ffi::granule_enc_str_ffi::dict_code_impl;
use crate::r3_f2_gp_ffi::p1_codecs_ffi::merge::build_dict_lookup;
use crate::r3_f2_gp_ffi::p1_codecs_ffi::summary::{rd_bytes, rd_u32, rd_u64};
use crate::r3_f2_gp_ffi::p1_codecs_ffi::{
    CBuildSharedCodecs, CDictLookup, CF2Rel, CPartCodecs, P1_SC_MAGIC, SIFT_PREAGG_PLAN_SIZE,
    sift_r3_p1_cdict_in, sift_r3_p1_mem_delete_release,
};
use crate::r3_f2_gp_ffi::p1_codecs_ffi::{CDictsEntry, SIFT_DICTS_CHUNK, dict_pack_nc};
use crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_ctx_create;
use crate::r3_f2_gp_ffi::{
    err_from_buf, invalid_err, raw_slice, scope_alloc, scope_free, status_from_eb,
};

pub(crate) fn shared_dict_code_impl(
    sc: &CBuildSharedCodecs,
    col: usize,
    s: *const c_char,
    len: u32,
) -> Result<u32, SiftError> {
    // SAFETY: `sc.dicts` and `sc.dict_hash` hold `sc.ncols` entries; `s` holds `len` bytes.
    let (d, lk) = unsafe { (&**sc.dicts.add(col), &*sc.dict_hash.add(col)) };
    if !lk.slots.is_null() {
        // SAFETY: hashes `s[..len]` and borrows hash slots + dictionary entry arrays.
        let (h, slots, target, dlens, dptrs) = unsafe {
            (
                sift_host_hash_bytes(s.cast::<u8>(), len as usize),
                raw_slice(lk.slots, (lk.mask as usize) + 1),
                raw_slice(s.cast::<u8>(), len as usize),
                raw_slice(d.len, d.n as usize),
                raw_slice(d.p, d.n as usize),
            )
        };
        if let Some(id) = dict_hash_lookup(slots, lk.mask, h, |id| {
            dlens[id] == len
                // SAFETY: `dptrs[id]` holds `len` readable bytes.
                && (len == 0 || unsafe { raw_slice(dptrs[id].cast::<u8>(), len as usize) } == target)
        }) {
            return Ok(id);
        }
    }
    dict_code_impl(d, s, len)
}

fn shared_codecs_serialize_impl(
    sc: &CBuildSharedCodecs,
) -> Result<(*mut c_void, usize), SiftError> {
    let mut buf = CStringInfoData {
        data: ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
        pad: 0,
    };
    sb_init(&mut buf)?;
    let res: Result<(), SiftError> = (|| {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pc = unsafe { &*sc.codecs };
        let nc = (sc.ncols as usize).max(1);
        sb_append(&mut buf, &P1_SC_MAGIC.to_ne_bytes())?;
        sb_append(&mut buf, &(sc.ncols as u32).to_ne_bytes())?;
        sb_append(&mut buf, &(sc.npromo as u32).to_ne_bytes())?;
        sb_append(
            &mut buf,
            &[u8::from(sc.has_preagg_plan), u8::from(sc.has_dictsec)],
        )?;
        sb_append(&mut buf, &sc.point_dir_colmask.to_ne_bytes())?;
        sb_append(&mut buf, &sc.skip_colmask.to_ne_bytes())?;
        sb_append_raw(&mut buf, sc.int_card, nc)?;
        sb_append_raw(
            &mut buf,
            sc.promos.cast::<u8>(),
            nc * core::mem::size_of::<CColPromo>(),
        )?;
        if sc.has_preagg_plan {
            sb_append(&mut buf, &sc.preagg_plan)?;
        }
        for c in 0..sc.ncols as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let d = unsafe { *sc.dicts.add(c) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let dn = if d.is_null() { 0 } else { unsafe { (*d).n } };
            sb_append(&mut buf, &dn.to_ne_bytes())?;
            if !d.is_null() {
                for i in 0..dn as usize {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let sl = unsafe { *(*d).len.add(i) };
                    sb_append(&mut buf, &sl.to_ne_bytes())?;
                    if sl > 0 {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let sp = unsafe { *(*d).p.add(i) };
                        sb_append_raw(&mut buf, sp.cast::<u8>(), sl as usize)?;
                    }
                }
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if !unsafe { (*pc.fsst.add(c)).is_null() } {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rl = unsafe { *pc.rawlen.add(c) };
                sb_append(&mut buf, &[1u8])?;
                sb_append(&mut buf, &rl.to_ne_bytes())?;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                sb_append_raw(&mut buf, unsafe { *pc.raw.add(c) }, rl as usize)?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            } else if !unsafe { (*pc.cdict.add(c)).is_null() } {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let rl = unsafe { *pc.rawlen.add(c) };
                sb_append(&mut buf, &[2u8])?;
                sb_append(&mut buf, &rl.to_ne_bytes())?;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                sb_append_raw(&mut buf, unsafe { *pc.raw.add(c) }, rl as usize)?;
            } else {
                sb_append(&mut buf, &[0u8])?;
            }
        }
        let dsec_len = if sc.has_dictsec {
            sc.dictsec.len as u32
        } else {
            0
        };
        sb_append(&mut buf, &dsec_len.to_ne_bytes())?;
        if sc.has_dictsec && sc.dictsec.len > 0 {
            sb_append_raw(&mut buf, sc.dictsec.data, sc.dictsec.len as usize)?;
        }
        Ok(())
    })();
    if let Err(e) = res {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(buf.data.cast()) };
        return Err(e);
    }
    Ok((buf.data.cast(), buf.len as usize))
}

pub(crate) unsafe fn rb_ctx_create_named(
    parent: *mut c_void,
    name: &core::ffi::CStr,
) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: creates child PG memory context under `parent`.
    let cx = unsafe { sift_r3_rb_ctx_create(parent, name.as_ptr(), &mut eb) };
    if cx.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    Ok(cx)
}

pub(crate) unsafe fn rb_ctx_create_pair(
    parent: *mut c_void,
    first_name: &core::ffi::CStr,
    second_name: &core::ffi::CStr,
    second_under_first: bool,
    on_err_first: unsafe extern "C" fn(*mut c_void),
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    // SAFETY: creates first PG memory context under `parent`.
    let first = unsafe { rb_ctx_create_named(parent, first_name)? };
    let p2 = if second_under_first { first } else { parent };
    // SAFETY: creates second PG memory context, cleaning up `first` on failure.
    match unsafe { rb_ctx_create_named(p2, second_name) } {
        Ok(second) => Ok((first, second)),
        Err(e) => {
            // SAFETY: deletes `first` context on allocation failure.
            unsafe { on_err_first(first) };
            Err(e)
        }
    }
}

fn shared_codecs_deserialize_impl(
    f: &CF2Rel,
    blob: *const c_void,
    len: usize,
) -> Result<*mut CBuildSharedCodecs, SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let old = unsafe { sift_r3_mcxt_current() };
    // SAFETY: creates shared codecs context.
    let cx = unsafe { rb_ctx_create_named(old, c"sift f2 shared codecs")? };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let _ = sift_r3_mcxt_switch(cx);
    }
    let res: Result<*mut CBuildSharedCodecs, SiftError> = (|| {
        let sc_ptr = scope_alloc(core::mem::size_of::<CBuildSharedCodecs>(), true)?
            .cast::<CBuildSharedCodecs>();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let sc = unsafe { &mut *sc_ptr };
        let mut p = blob.cast::<u8>();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let end = unsafe { p.add(len) };
        let magic = rd_u32(&mut p, end)?;
        let nc = rd_u32(&mut p, end)? as c_int;
        if magic != P1_SC_MAGIC || nc != f.ncols {
            return Err(invalid_err("sift: corrupt shared codecs blob"));
        }
        let nalloc = (nc as usize).max(1);
        sc.cx = cx;
        sc.ncols = nc;
        sc.npromo = rd_u32(&mut p, end)? as c_int;
        let mut fl = [0u8; 2];
        rd_bytes(&mut p, end, fl.as_mut_ptr(), 2)?;
        sc.has_preagg_plan = fl[0] != 0;
        sc.has_dictsec = fl[1] != 0;
        sc.point_dir_colmask = rd_u64(&mut p, end)?;
        sc.skip_colmask = rd_u64(&mut p, end)?;
        sc.int_card = scope_alloc(nalloc, false)?.cast();
        sc.promos = scope_alloc(nalloc * core::mem::size_of::<CColPromo>(), false)?.cast();
        rd_bytes(&mut p, end, sc.int_card, nalloc)?;
        rd_bytes(
            &mut p,
            end,
            sc.promos.cast::<u8>(),
            nalloc * core::mem::size_of::<CColPromo>(),
        )?;
        if sc.has_preagg_plan {
            rd_bytes(
                &mut p,
                end,
                sc.preagg_plan.as_mut_ptr(),
                SIFT_PREAGG_PLAN_SIZE,
            )?;
        }
        sc.dicts = scope_alloc(nalloc * core::mem::size_of::<*mut CR3DictEnc>(), true)?.cast();
        sc.dict_hash = scope_alloc(nalloc * core::mem::size_of::<CDictLookup>(), true)?.cast();
        sc.codecs = scope_alloc(core::mem::size_of::<CPartCodecs>(), true)?.cast();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pc = unsafe { &mut *sc.codecs };
        pc.ncols = sc.ncols;
        pc.fsst = scope_alloc(nalloc * core::mem::size_of::<*mut c_void>(), true)?.cast();
        pc.cdict = scope_alloc(nalloc * core::mem::size_of::<*mut c_void>(), true)?.cast();
        pc.raw = scope_alloc(nalloc * core::mem::size_of::<*mut u8>(), true)?.cast();
        pc.rawlen = scope_alloc(nalloc * 4, true)?.cast();
        for c in 0..sc.ncols as usize {
            let dn = rd_u32(&mut p, end)?;
            if dn > 0 {
                let d_ptr =
                    scope_alloc(core::mem::size_of::<CR3DictEnc>(), true)?.cast::<CR3DictEnc>();
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let d = unsafe { &mut *d_ptr };
                d.n = dn;
                d.p = scope_alloc((dn as usize) * core::mem::size_of::<*const c_char>(), false)?
                    .cast();
                d.len = scope_alloc((dn as usize) * 4, false)?.cast();
                for i in 0..dn as usize {
                    let sl = rd_u32(&mut p, end)?;
                    if (end as usize).saturating_sub(p as usize) < sl as usize {
                        return Err(invalid_err("sift: shared dict truncated"));
                    }
                    let sp = if sl > 0 {
                        let dst = scope_alloc(sl as usize, false)?.cast::<u8>();
                        // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
                        unsafe { ptr::copy_nonoverlapping(p, dst, sl as usize) };
                        dst.cast::<c_char>().cast_const()
                    } else {
                        c"".as_ptr()
                    };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    p = unsafe { p.add(sl as usize) };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        *d.len.add(i) = sl;
                        *d.p.add(i) = sp;
                    }
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *sc.dicts.add(c) = d_ptr };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                build_dict_lookup(d, unsafe { &mut *sc.dict_hash.add(c) })?;
            }
            let mut ck = 0u8;
            rd_bytes(&mut p, end, &mut ck, 1)?;
            if ck == 1 {
                let rl = rd_u32(&mut p, end)?;
                let raw = scope_alloc(rl as usize, false)?.cast::<u8>();
                let t = scope_alloc(SIFT_FSST_SIZE, false)?;
                rd_bytes(&mut p, end, raw, rl as usize)?;
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                if unsafe { sift_fsst_read_table(t, raw, rl) } != rl {
                    return Err(invalid_err("sift: shared fsst table corrupt"));
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    *pc.fsst.add(c) = t;
                    *pc.raw.add(c) = raw;
                    *pc.rawlen.add(c) = rl;
                }
                pc.nentries += 1;
            } else if ck == 2 {
                let rl = rd_u32(&mut p, end)?;
                let raw = scope_alloc(rl as usize, false)?.cast::<u8>();
                rd_bytes(&mut p, end, raw, rl as usize)?;
                let mut cb: *mut c_void = ptr::null_mut();
                let mut cdict: *mut c_void = ptr::null_mut();
                crate::guard::host_try(|eb| {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        sift_r3_p1_cdict_in(cx, raw.cast(), rl as usize, &mut cb, &mut cdict, eb)
                    }
                })?;
                if !cdict.is_null() {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        *pc.cdict.add(c) = cdict;
                        *pc.raw.add(c) = raw;
                        *pc.rawlen.add(c) = rl;
                    }
                    pc.nentries += 1;
                }
            }
        }
        let dsec_len = rd_u32(&mut p, end)? as usize;
        if dsec_len > 0 {
            if (end as usize).saturating_sub(p as usize) < dsec_len {
                return Err(invalid_err("sift: shared dictsec truncated"));
            }
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { sift_r3_part_buf_append(&mut sc.dictsec, p.cast(), dsec_len as u64, eb) }
            })?;
            sc.has_dictsec = true;
        }
        Ok(sc_ptr)
    })();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let _ = sift_r3_mcxt_switch(old);
    }
    if res.is_err() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_p1_mem_delete_release(cx) };
    }
    res
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_shared_codecs_free(sc: *mut CBuildSharedCodecs) {
    if !sc.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_p1_mem_delete_release((*sc).cx) };
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_shared_codecs_serialize(
    sc: *const CBuildSharedCodecs,
    out_ptr: *mut *mut c_void,
    out_len: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let (p, l) = shared_codecs_serialize_impl(unsafe { &*sc })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *out_ptr = p;
            *out_len = l;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_shared_codecs_deserialize(
    f: *const CF2Rel,
    blob: *const c_void,
    len: usize,
    out: *mut *mut CBuildSharedCodecs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let sc = shared_codecs_deserialize_impl(unsafe { &*f }, blob, len)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = sc };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_shared_dict_code(
    sc: *const CBuildSharedCodecs,
    col: c_int,
    s: *const c_char,
    len: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let code = shared_dict_code_impl(unsafe { &*sc }, col as usize, s, len)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = code };
        Ok(())
    })
}

fn encode_str_dict_sec(
    sec: &mut CPartBuf,
    c: usize,
    d: &CR3DictEnc,
    pol: &SiftCcPolicy,
) -> Result<CDictsEntry, SiftError> {
    let nchunks = d.n.div_ceil(SIFT_DICTS_CHUNK);
    let mut ent = CDictsEntry {
        col: c as u16,
        nchunks: dict_pack_nc(SIFT_DICT_KIND_STR, nchunks),
        n: d.n,
        off: sec.len,
        len: 0,
    };
    let mut from = 0u32;
    let mut eb = SiftErrBuf::zeroed();
    while from < d.n {
        let cnt = SIFT_DICTS_CHUNK.min(d.n - from);
        let mut off = vec![0u32; cnt as usize + 1];
        let mut bytes = Vec::new();
        for i in 0..cnt as usize {
            let idx = from as usize + i;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let sl = unsafe { *d.len.add(idx) } as usize;
            if sl > 0 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let sp = unsafe { *d.p.add(idx) };
                // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
                bytes.extend_from_slice(unsafe { slice::from_raw_parts(sp.cast::<u8>(), sl) });
            }
            off[i + 1] = bytes.len() as u32;
        }
        let mut ptr_out: *mut u8 = ptr::null_mut();
        let mut len_out = 0usize;
        let mut cap_out = 0usize;
        let mut used_dict = false;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let st = unsafe {
            sift_rs_cc_encode_strs(
                off.as_ptr(),
                bytes.as_ptr().cast::<c_char>(),
                cnt,
                pol,
                ptr::null_mut(),
                ptr::null(),
                &mut used_dict,
                &mut ptr_out,
                &mut len_out,
                &mut cap_out,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            if !ptr_out.is_null() {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_rs_cc_buf_free(ptr_out, len_out, cap_out) };
            }
            return Err(err_from_buf(st, &eb));
        }
        let ch: [u32; 2] = [len_out as u32, cnt];
        let r: Result<(), SiftError> = (|| {
            crate::guard::host_try(|eb| {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_part_buf_append(sec, ch.as_ptr().cast(), 8, eb) }
            })?;
            let st2 =
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_part_buf_append(sec, ptr_out.cast(), len_out as u64, &mut eb) };
            if st2 != SiftStatus::Ok {
                return Err(err_from_buf(st2, &eb));
            }
            crate::guard::host_try(|eb| {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_f2d_gran_part_buf_pad8(sec, eb) }
            })?;
            Ok(())
        })();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_rs_cc_buf_free(ptr_out, len_out, cap_out) };
        r?;
        from += SIFT_DICTS_CHUNK;
    }
    ent.len = sec.len - ent.off;
    Ok(ent)
}

pub(super) fn build_dictsec(
    sc: &mut CBuildSharedCodecs,
    f: &CF2Rel,
    tier: c_int,
) -> Result<(), SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let pc = unsafe { &*sc.codecs };
    let mut nd = pc.nentries as usize;
    for c in 0..sc.ncols as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if !unsafe { (*sc.dicts.add(c)).is_null() } {
            nd += 1;
        }
    }
    if nd == 0 {
        return Ok(());
    }
    let mut pol = SiftCcPolicy {
        mode: 0,
        alg: 0,
        level: 0,
        explicit_encs: 0,
        encs: 0,
        fast_decode: 0,
    };
    cc_policy_tier_impl(&mut pol, tier, f.spec.compress_alg);
    let mut ent = vec![CDictsEntry::default(); nd];
    let hdr: [u32; 2] = [nd as u32, 0];
    crate::guard::host_try(|eb| {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_part_buf_append(&mut sc.dictsec, hdr.as_ptr().cast(), 8, eb) }
    })?;
    crate::guard::host_try(|eb| {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_f2d_gran_part_buf_zero(
                &mut sc.dictsec,
                (nd * core::mem::size_of::<CDictsEntry>()) as u64,
                eb,
            )
        }
    })?;
    let mut k = 0usize;
    for c in 0..sc.ncols as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let dp = unsafe { *sc.dicts.add(c) };
        if !dp.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            ent[k] = encode_str_dict_sec(&mut sc.dictsec, c, unsafe { &*dp }, &pol)?;
            k += 1;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        } else if !unsafe { (*pc.raw.add(c)).is_null() } {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let is_zstd = !unsafe { (*pc.cdict.add(c)).is_null() };
            let kind = if is_zstd {
                SIFT_DICT_KIND_ZSTD
            } else {
                SIFT_DICT_KIND_FSST
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let rl = unsafe { *pc.rawlen.add(c) };
            let n = if is_zstd {
                rl
            } else {
                // `nsym` is the first `u32` (offset 0) of `SiftFsst`.
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *(*pc.fsst.add(c)).cast::<u32>() }
            };
            ent[k] = CDictsEntry {
                col: c as u16,
                nchunks: dict_pack_nc(kind, 0),
                n,
                off: sc.dictsec.len,
                len: rl as u64,
            };
            k += 1;
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_r3_part_buf_append(&mut sc.dictsec, (*pc.raw.add(c)).cast(), rl as u64, eb)
                }
            })?;
            crate::guard::host_try(|eb| {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_f2d_gran_part_buf_pad8(&mut sc.dictsec, eb) }
            })?;
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        ptr::copy_nonoverlapping(
            ent.as_ptr().cast::<u8>(),
            sc.dictsec.data.add(8),
            nd * core::mem::size_of::<CDictsEntry>(),
        );
    }
    sc.has_dictsec = true;
    Ok(())
}
