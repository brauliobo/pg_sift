use crate::codec_policy::SiftCcPolicy;
use crate::f2::storage::abi::base::sift_f2d_mcxt_create;
use crate::f2::storage::abi::base::{CColPromo, CPartBuf};
use crate::f2::storage::abi::granule::{
    SIFT_DICT_KIND_FSST, SIFT_DICT_KIND_STR, SIFT_DICT_KIND_ZSTD, SIFT_FSST_SIZE, sift_f2d_gran_part_buf_pad8,
    sift_f2d_gran_part_buf_zero, sift_fsst_read_table,
};
use crate::f2::storage::abi::granule_gp::{CR3DictEnc, sift_r3_mcxt_current, sift_r3_part_buf_append};
use crate::f2::storage::codec::blob::sift_rs_cc_encode_strs;
use crate::f2::storage::codec::p1::merge::build_dict_lookup;
use crate::f2::storage::codec::p1::summary::{rd_bytes, rd_u32, rd_u64};
use crate::f2::storage::codec::p1::{
    CBuildSharedCodecs, CDictLookup, CDictsEntry, CF2Rel, CPartCodecs, P1_SC_MAGIC, SIFT_DICTS_CHUNK,
    SIFT_PREAGG_PLAN_SIZE, dict_pack_nc, sift_r3_p1_cdict_in, sift_r3_p1_mem_delete_release,
};
use crate::f2::storage::common::{invalid_err, raw_slice, scope_alloc};
use crate::f2::storage::granule::enc::cc_policy_tier_impl;
use crate::f2::storage::granule::enc_str::dict_code_impl;
use core::ffi::{c_char, c_int};

use sift_abi::HostMemCtx;
use sift_f2_l0::p1_observe::dict_hash_lookup;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::hash::hash_bytes;
use sift_pg_base::host_result;
pub(crate) fn shared_dict_code_impl(sc: &CBuildSharedCodecs, col: usize, target: &[u8]) -> Result<u32, SiftError> {
    // SAFETY: `sc` owns `sc.dicts` and `sc.dict_hash` for `col < sc.ncols`.
    unsafe {
        let len = target.len() as u32;
        let nc = sc.ncols.max(0) as usize;
        let (d, lk) = (&*raw_slice(sc.dicts, nc)[col], &raw_slice(sc.dict_hash, nc)[col]);
        if !lk.slots.is_null() {
            let (h, slots, dlens, dptrs) = (
                hash_bytes(target),
                raw_slice(lk.slots, (lk.mask as usize) + 1),
                raw_slice(d.len, d.n as usize),
                raw_slice(d.p, d.n as usize),
            );
            if let Some(id) = dict_hash_lookup(slots, lk.mask, h, |id| {
                dlens[id] == len && (len == 0 || raw_slice(dptrs[id].cast::<u8>(), len as usize) == target)
            }) {
                return Ok(id);
            }
        }
        dict_code_impl(d, target)
    }
}
pub(crate) fn sift_r3_shared_codecs_serialize(sc: &CBuildSharedCodecs) -> Vec<u8> {
    let mut buf = Vec::new();
    // SAFETY: `sc` owns its codecs, promos, dicts, and dictsec allocations.
    unsafe {
        let pc = &*sc.codecs;
        let nc = (sc.ncols as usize).max(1);
        buf.extend_from_slice(&P1_SC_MAGIC.to_ne_bytes());
        buf.extend_from_slice(&(sc.ncols as u32).to_ne_bytes());
        buf.extend_from_slice(&(sc.npromo as u32).to_ne_bytes());
        buf.extend_from_slice(&[u8::from(sc.has_preagg_plan), u8::from(sc.has_dictsec)]);
        buf.extend_from_slice(&sc.point_dir_colmask.to_ne_bytes());
        buf.extend_from_slice(&sc.skip_colmask.to_ne_bytes());
        buf.extend_from_slice({ opt_slice(sc.int_card, nc) });
        buf.extend_from_slice({ opt_slice(sc.promos.cast::<u8>(), nc * core::mem::size_of::<CColPromo>()) });
        if sc.has_preagg_plan {
            buf.extend_from_slice(opt_slice(core::ptr::from_ref(&sc.preagg_plan).cast(), SIFT_PREAGG_PLAN_SIZE));
        }
        let nc = sc.ncols as usize;
        let fsst = opt_slice(pc.fsst, nc);
        let cdict = opt_slice(pc.cdict, nc);
        let lengths = opt_slice(pc.rawlen, nc);
        let raw = opt_slice(pc.raw, nc);
        for (c, &d) in opt_slice(sc.dicts, nc).iter().enumerate() {
            let dict = d.as_ref();
            let dn = dict.map_or(0, |d| d.n);
            buf.extend_from_slice(&dn.to_ne_bytes());
            if let Some(dict) = dict {
                let pointers = opt_slice(dict.p, dn as usize);
                let sizes = opt_slice(dict.len, dn as usize);
                for (&sp, &sl) in pointers.iter().zip(sizes) {
                    buf.extend_from_slice(&sl.to_ne_bytes());
                    if sl > 0 {
                        buf.extend_from_slice({ opt_slice(sp.cast::<u8>(), sl as usize) });
                    }
                }
            }
            let kind = if !fsst[c].is_null() {
                1
            } else if !cdict[c].is_null() {
                2
            } else {
                0
            };
            buf.extend_from_slice(&[kind]);
            if kind != 0 {
                buf.extend_from_slice(&lengths[c].to_ne_bytes());
                buf.extend_from_slice({ opt_slice(raw[c], lengths[c] as usize) });
            }
        }
        let dsec_len = if sc.has_dictsec { sc.dictsec.len as u32 } else { 0 };
        buf.extend_from_slice(&dsec_len.to_ne_bytes());
        if sc.has_dictsec && sc.dictsec.len > 0 {
            buf.extend_from_slice({ opt_slice(sc.dictsec.data, sc.dictsec.len as usize) });
        }
    }
    buf
}
pub(super) fn release_shared(sc: &CBuildSharedCodecs) {
    unsafe { sift_r3_p1_mem_delete_release(&*sc.cx) }
}
pub(crate) fn sift_r3_shared_codecs_deserialize(
    f: &CF2Rel,
    blob: &[u8],
) -> Result<super::CodecOwner<CBuildSharedCodecs>, SiftError> {
    // SAFETY: allocates and populates `CBuildSharedCodecs` in its dedicated child memory context.
    unsafe {
        let old = sift_r3_mcxt_current();
        let cx = sift_f2d_mcxt_create(Some(&*old), c"sift f2 shared codecs")?.into_raw();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let res: Result<super::CodecOwner<CBuildSharedCodecs>, SiftError> = (|| {
            let sc_ptr = scope_alloc(core::mem::size_of::<CBuildSharedCodecs>(), true)?
                .leak()
                .as_mut_ptr()
                .cast::<CBuildSharedCodecs>();
            let sc = &mut *sc_ptr;
            let mut cur = blob;
            let magic = rd_u32(&mut cur)?;
            let nc = rd_u32(&mut cur)? as i32;
            if magic != P1_SC_MAGIC || nc != f.ncols {
                return Err(invalid_err("sift: corrupt shared codecs blob"));
            }
            let nalloc = (nc as usize).max(1);
            sc.cx = cx;
            sc.ncols = nc;
            sc.npromo = rd_u32(&mut cur)? as i32;
            let mut fl = [0u8; 2];
            rd_bytes(&mut cur, &mut fl)?;
            sc.has_preagg_plan = fl[0] != 0;
            sc.has_dictsec = fl[1] != 0;
            sc.point_dir_colmask = rd_u64(&mut cur)?;
            sc.skip_colmask = rd_u64(&mut cur)?;
            sc.int_card = read_alloc(&*cx, &mut cur, nalloc)?.as_mut_ptr();
            sc.promos = read_alloc(&*cx, &mut cur, nalloc * core::mem::size_of::<CColPromo>())?.as_mut_ptr().cast();
            if sc.has_preagg_plan {
                let bytes = cur
                    .split_off(..SIFT_PREAGG_PLAN_SIZE)
                    .ok_or_else(|| invalid_err("truncated pre-aggregation plan"))?;
                sift_pg_base::guard::write_slice(core::ptr::from_mut(&mut sc.preagg_plan).cast(), bytes);
            }
            sc.dicts = scope_alloc(nalloc * core::mem::size_of::<*mut CR3DictEnc>(), true)?.leak().as_mut_ptr().cast();
            sc.dict_hash = scope_alloc(nalloc * core::mem::size_of::<CDictLookup>(), true)?.leak().as_mut_ptr().cast();
            sc.codecs = scope_alloc(core::mem::size_of::<CPartCodecs>(), true)?.leak().as_mut_ptr().cast();
            let pc = &mut *sc.codecs;
            pc.ncols = sc.ncols;
            pc.fsst = scope_alloc(nalloc * core::mem::size_of::<usize>(), true)?.leak().as_mut_ptr().cast();
            pc.cdict = scope_alloc(nalloc * core::mem::size_of::<usize>(), true)?.leak().as_mut_ptr().cast();
            pc.raw = scope_alloc(nalloc * core::mem::size_of::<*mut u8>(), true)?.leak().as_mut_ptr().cast();
            pc.rawlen = scope_alloc(nalloc * 4, true)?.leak().as_mut_ptr().cast();
            let dicts_sl = sift_pg_base::guard::opt_slice_mut(sc.dicts, nalloc);
            let hashes_sl = sift_pg_base::guard::opt_slice_mut(sc.dict_hash, nalloc);
            let fsst_sl = sift_pg_base::guard::opt_slice_mut(pc.fsst, nalloc);
            let cdict_sl = sift_pg_base::guard::opt_slice_mut(pc.cdict, nalloc);
            let raw_sl = sift_pg_base::guard::opt_slice_mut(pc.raw, nalloc);
            let rawlen_sl = sift_pg_base::guard::opt_slice_mut(pc.rawlen, nalloc);
            for c in 0..sc.ncols as usize {
                let dn = rd_u32(&mut cur)?;
                if dn > 0 {
                    let d_ptr =
                        scope_alloc(core::mem::size_of::<CR3DictEnc>(), true)?.leak().as_mut_ptr().cast::<CR3DictEnc>();
                    let d = &mut *d_ptr;
                    d.n = dn;
                    d.p = scope_alloc((dn as usize) * core::mem::size_of::<*const c_char>(), false)?
                        .leak()
                        .as_mut_ptr()
                        .cast();
                    d.len = scope_alloc((dn as usize) * 4, false)?.leak().as_mut_ptr().cast();
                    let d_len_sl = sift_pg_base::guard::opt_slice_mut(d.len, dn as usize);
                    let d_p_sl = sift_pg_base::guard::opt_slice_mut(d.p, dn as usize);
                    for i in 0..dn as usize {
                        let sl = rd_u32(&mut cur)?;
                        if cur.len() < sl as usize {
                            return Err(invalid_err("sift: shared dict truncated"));
                        }
                        let (word, rest) = cur.split_at(sl as usize);
                        cur = rest;
                        let sp = if sl > 0 {
                            let dst = scope_alloc(sl as usize, false)?.leak().as_mut_ptr().cast::<u8>();
                            sift_pg_base::guard::copy_opt(word.as_ptr(), dst, sl as usize);
                            dst.cast::<c_char>().cast_const()
                        } else {
                            c"".as_ptr()
                        };
                        d_len_sl[i] = sl;
                        d_p_sl[i] = sp;
                    }
                    dicts_sl[c] = d_ptr;
                    build_dict_lookup(d, &mut hashes_sl[c])?;
                }
                let mut ck = [0u8; 1];
                rd_bytes(&mut cur, &mut ck)?;
                if ck[0] == 1 {
                    let rl = rd_u32(&mut cur)?;
                    let raw = read_alloc(&*cx, &mut cur, rl as usize)?.as_mut_ptr();
                    let t = scope_alloc(SIFT_FSST_SIZE, false)?.leak().as_mut_ptr();
                    if sift_fsst_read_table(t.cast(), raw, rl) != rl {
                        return Err(invalid_err("sift: shared fsst table corrupt"));
                    }
                    fsst_sl[c] = t.cast();
                    raw_sl[c] = raw;
                    rawlen_sl[c] = rl;
                    pc.nentries += 1;
                } else if ck[0] == 2 {
                    let rl = rd_u32(&mut cur)?;
                    let raw = read_alloc(&*cx, &mut cur, rl as usize)?;
                    let (_cb, cdict) = sift_r3_p1_cdict_in(&*cx, raw)?;
                    if !cdict.is_null() {
                        cdict_sl[c] = cdict;
                        raw_sl[c] = raw.as_mut_ptr();
                        rawlen_sl[c] = rl;
                        pc.nentries += 1;
                    }
                }
            }
            let dsec_len = rd_u32(&mut cur)? as usize;
            if dsec_len > 0 {
                if cur.len() < dsec_len {
                    return Err(invalid_err("sift: shared dictsec truncated"));
                }
                sift_pg_col::gran::host::part_buf_append(&mut sc.dictsec, &cur[..dsec_len])?;
                sc.has_dictsec = true;
            }
            Ok(super::CodecOwner::new(sc, release_shared))
        })();
        drop(_mcxt);
        if res.is_err() {
            sift_r3_p1_mem_delete_release(&*cx);
        }
        res
    }
}
fn read_alloc<'a>(cx: &'a HostMemCtx, cur: &mut &[u8], len: usize) -> Result<&'a mut [u8], SiftError> {
    let bytes = cur.split_off(..len).ok_or_else(|| invalid_err("sift: p1 summary truncated"))?;
    use sift_pg_base::pg::{McxtOps, context};
    unsafe { context(cx.as_ptr()) }.alloc_slice(bytes)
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
        nchunks: dict_pack_nc(SIFT_DICT_KIND_STR as i32, nchunks),
        n: d.n,
        off: sec.len,
        len: 0,
    };
    for from in (0..d.n).step_by(SIFT_DICTS_CHUNK as usize) {
        unsafe {
            let cnt = SIFT_DICTS_CHUNK.min(d.n - from);
            let mut off = vec![0u32; cnt as usize + 1];
            let mut bytes = Vec::new();
            for i in 0..cnt as usize {
                let idx = from as usize + i;
                let sl = (*d.len.add(idx)) as usize;
                if sl > 0 {
                    let sp = *d.p.add(idx);
                    bytes.extend_from_slice(opt_slice(sp.cast::<u8>(), sl));
                }
                off[i + 1] = bytes.len() as u32;
            }
            let blob = sift_rs_cc_encode_strs(&off, &bytes, Some(pol), None, None)?;
            let ch: [u32; 2] = [blob.len() as u32, cnt];
            sift_pg_col::gran::host::part_buf_append(sec, &ch)?;
            sift_pg_base::host_result!(sift_r3_part_buf_append(sec, &blob))?;
            host_result!(sift_f2d_gran_part_buf_pad8(sec))?;
        }
    }
    ent.len = sec.len - ent.off;
    Ok(ent)
}
pub(super) fn build_dictsec(sc: &mut CBuildSharedCodecs, f: &CF2Rel, tier: c_int) -> Result<(), SiftError> {
    unsafe {
        let pc = &*sc.codecs;
        let mut nd = pc.nentries as usize;
        for c in 0..sc.ncols as usize {
            if !(*sc.dicts.add(c)).is_null() {
                nd += 1;
            }
        }
        if nd == 0 {
            return Ok(());
        }
        let mut pol = SiftCcPolicy { mode: 0, alg: 0, level: 0, explicit_encs: 0, encs: 0, fast_decode: 0 };
        cc_policy_tier_impl(&mut pol, tier, f.spec.compress_alg);
        let mut ent = vec![CDictsEntry::default(); nd];
        let hdr: [u32; 2] = [nd as u32, 0];
        sift_pg_col::gran::host::part_buf_append(&mut sc.dictsec, &hdr)?;
        host_result!(sift_f2d_gran_part_buf_zero(&mut sc.dictsec, (nd * core::mem::size_of::<CDictsEntry>()) as u64))?;
        let mut k = 0usize;
        for (c, &dp) in opt_slice(sc.dicts, sc.ncols.max(0) as usize).iter().enumerate() {
            if !dp.is_null() {
                ent[k] = encode_str_dict_sec(&mut sc.dictsec, c, &*dp, &pol)?;
                k += 1;
            } else if !(*pc.raw.add(c)).is_null() {
                let is_zstd = !(*pc.cdict.add(c)).is_null();
                let kind = if is_zstd { SIFT_DICT_KIND_ZSTD } else { SIFT_DICT_KIND_FSST };
                let rl = *pc.rawlen.add(c);
                let n = if is_zstd { rl } else { *(*pc.fsst.add(c)).cast::<u32>() };
                ent[k] = CDictsEntry {
                    col: c as u16,
                    nchunks: dict_pack_nc(i32::from(kind), 0),
                    n,
                    off: sc.dictsec.len,
                    len: rl as u64,
                };
                k += 1;
                sift_pg_col::gran::host::part_buf_append(
                    &mut sc.dictsec,
                    opt_slice((*pc.raw.add(c)).cast::<u8>(), rl as usize),
                )?;
                host_result!(sift_f2d_gran_part_buf_pad8(&mut sc.dictsec))?;
            }
        }
        sift_pg_base::guard::copy_opt(
            ent.as_ptr().cast::<u8>(),
            sc.dictsec.data.add(8),
            nd * core::mem::size_of::<CDictsEntry>(),
        );
        sc.has_dictsec = true;
        Ok(())
    }
}
