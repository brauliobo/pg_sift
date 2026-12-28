use super::{
    CDkArgs, CShmKeyedProbeKey, CShmKeyedProbeVal, CShmKeyedScopeKey, CSiftConnStamp,
    keyed_local_drop,
};
use crate::guard::opt_slice;
use crate::plan::dim::keyed::{
    keyed_close_fallback, keyed_extract_key, keyed_fallback_open, keyed_hash_key,
    keyed_local_probe_find, keyed_local_probe_keep, keyed_next_finish, keyed_next_outer,
    keyed_next_start, keyed_publish_guards, keyed_readable, keyed_run_inner, keyed_setup_shm_local,
    keyed_shm_find, keyed_shm_insert, keyed_shm_lookup, keyed_shm_note_bytes, keyed_shm_upsert,
    keyed_stamp, keyed_store_hit,
};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_agg_vexpr::dim_cache_keyed::{
    CanPublishShmArgs, KEYED_INLINE_CAP, KeyedLocalCache, can_publish_shm, pack_shm_probe_val,
    probe_key_hash, unpack_shm_probe_val,
};
use sift_host::SiftError;
fn store_hit_slot(
    k: *mut sift_abi::PgNode,
    rbytes: &[u8],
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    let mut st = CDkArgs {
        k: k.cast(),
        bytes_a: rbytes.as_ptr(),
        u32_a: rbytes.len() as u32,
        ..CDkArgs::default()
    };
    keyed_store_hit(&mut st)?;
    Ok(st.ptr_a.cast())
}
fn fill_probe_key_via_host(
    k: *mut sift_abi::PgNode,
    generation: u64,
    key_ptr: *const u8,
    klen: u32,
) -> Result<(CShmKeyedProbeKey, u64), sift_host::SiftError> {
    let mut a = CDkArgs {
        k: k.cast(),
        bytes_a: key_ptr,
        u32_a: klen,
        ..CDkArgs::default()
    };
    keyed_hash_key(&mut a)?;
    let pkey = CShmKeyedProbeKey {
        generation,
        key_h1: a.u64_a,
        key_h2: a.u64_b,
        key_len: klen,
        pad: 0,
    };
    let phash = probe_key_hash(generation, a.u64_a, a.u64_b);
    Ok((pkey, phash))
}
#[derive(Debug)]
pub struct KeyedShmOpenRunArgs<'a0, 'a1, 'a2, 'a3> {
    pub k: *mut sift_abi::PgNode,
    pub set: u32,
    pub sk: &'a0 CShmKeyedScopeKey,
    pub cur_expr: u64,
    pub cur_type: u64,
    pub type_sensitive: bool,
    pub limit_bytes: usize,
    pub g_out: &'a1 mut u64,
    pub st_out: &'a2 mut CSiftConnStamp,
    pub c_out: &'a3 mut *mut sift_abi::PgNode,
}
pub fn keyed_shm_open_run(
    KeyedShmOpenRunArgs {
        k,
        set,
        sk,
        cur_expr,
        cur_type,
        type_sensitive,
        limit_bytes,
        g_out,
        st_out,
        c_out,
    }: KeyedShmOpenRunArgs<'_, '_, '_, '_>,
) -> Result<bool, SiftError> {
    let mut a = CDkArgs {
        k: k.cast(),
        u32_a: set,
        skey: *sk,
        u64_a: cur_expr,
        u64_b: cur_type,
        flag_a: type_sensitive,
        ..CDkArgs::default()
    };
    keyed_shm_find(&mut a)?;
    let mut found_gen = a.u64_c;
    let mut found_stamp = a.stamp;
    let mut readable = false;
    if a.flag_b {
        let mut ra = CDkArgs {
            k: k.cast(),
            stamp: found_stamp,
            ..CDkArgs::default()
        };
        keyed_readable(&mut ra)?;
        readable = ra.flag_b;
    }
    if !readable {
        let mut stale_gen = found_gen;
        let mut sa = CDkArgs {
            k: k.cast(),
            ..CDkArgs::default()
        };
        keyed_stamp(&mut sa)?;
        if !sa.flag_b {
            return Ok(false);
        }
        loop {
            let mut ua = CDkArgs {
                k: k.cast(),
                u32_a: set,
                skey: *sk,
                u64_a: cur_expr,
                u64_b: cur_type,
                u64_c: stale_gen,
                flag_a: type_sensitive,
                ..CDkArgs::default()
            };
            keyed_shm_upsert(&mut ua)?;
            if !ua.flag_b {
                found_gen = ua.u64_c;
                found_stamp = ua.stamp;
                break;
            }
            let mut ra = CDkArgs {
                k: k.cast(),
                stamp: ua.stamp,
                ..CDkArgs::default()
            };
            keyed_readable(&mut ra)?;
            if ra.flag_b {
                found_gen = ua.u64_c;
                found_stamp = ua.stamp;
                break;
            }
            stale_gen = ua.u64_c;
        }
    }
    let cache = Box::into_raw(Box::new(KeyedLocalCache::new(limit_bytes))).cast::<c_void>();
    let mut reg = CDkArgs {
        k: k.cast(),
        ptr_a: cache,
        ..CDkArgs::default()
    };
    if let Err(e) = keyed_setup_shm_local(&mut reg) {
        unsafe { keyed_local_drop(cache.cast()) };
        return Err(e);
    }
    *g_out = found_gen;
    *st_out = found_stamp;
    *c_out = cache.cast();
    Ok(true)
}
fn keyed_probe_run(
    k: *mut sift_abi::PgNode,
    outer: *mut sift_abi::PgNode,
    shm_active: bool,
    shm_gen: u64,
    local_cache: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        let mut ex = CDkArgs {
            k: k.cast(),
            ptr_a: outer.cast(),
            ..CDkArgs::default()
        };
        keyed_extract_key(&mut ex)?;
        let key_ptr = ex.bytes_a;
        let klen = ex.u32_a;
        if shm_active {
            let (cache, kbytes) = (
                &mut *local_cache.cast::<KeyedLocalCache>(),
                opt_slice(key_ptr, klen as usize),
            );
            if let Some(hit) = cache.lookup(kbytes) {
                return match hit {
                    Some(rbytes) => store_hit_slot(k, rbytes),
                    None => Ok(ptr::null_mut()),
                };
            }
            if (klen as usize) <= KEYED_INLINE_CAP {
                let (pkey, phash) = fill_probe_key_via_host(k, shm_gen, key_ptr, klen)?;
                let mut lu = CDkArgs {
                    k: k.cast(),
                    pkey,
                    u64_a: phash,
                    ..CDkArgs::default()
                };
                keyed_shm_lookup(&mut lu)?;
                if lu.flag_b {
                    let data = lu.pval.data.as_ptr().cast::<u8>();
                    let bytes = core::slice::from_raw_parts(data, lu.pval.data.len());
                    if let Some(row_opt) = unpack_shm_probe_val(
                        kbytes,
                        lu.pval.key_len,
                        lu.pval.row_len,
                        lu.pval.has_row,
                        bytes,
                    ) {
                        cache.insert(kbytes, row_opt, false);
                        return match row_opt {
                            Some(rbytes) => store_hit_slot(k, rbytes),
                            None => Ok(ptr::null_mut()),
                        };
                    }
                }
            }
        } else {
            let mut lf = CDkArgs {
                k: k.cast(),
                bytes_a: key_ptr,
                u32_a: klen,
                ..CDkArgs::default()
            };
            keyed_local_probe_find(&mut lf)?;
            if lf.flag_b {
                return Ok(lf.ptr_a.cast());
            }
        }
        let mut ri = CDkArgs {
            k: k.cast(),
            ..CDkArgs::default()
        };
        keyed_run_inner(&mut ri)?;
        if shm_active {
            let (cache, kbytes, rbytes) = (
                &mut *local_cache.cast::<KeyedLocalCache>(),
                opt_slice(key_ptr, klen as usize),
                (!ri.bytes_a.is_null()).then(|| opt_slice(ri.bytes_a, ri.u32_a as usize)),
            );
            cache.insert(kbytes, rbytes, true);
        } else if !ri.flag_b {
            let mut kp = CDkArgs {
                k: k.cast(),
                bytes_a: key_ptr,
                u32_a: klen,
                bytes_b: ri.bytes_a,
                u32_b: ri.u32_a,
                ..CDkArgs::default()
            };
            keyed_local_probe_keep(&mut kp)?;
        }
        Ok(ri.ptr_a.cast())
    }
}
#[derive(Debug)]
pub struct KeyedCloseRunArgs {
    pub k: *mut sift_abi::PgNode,
    pub shm_active: bool,
    pub shm_gen: u64,
    pub shm_expr_open: u64,
    pub shm_type_open: u64,
    pub local_expr_open: u64,
    pub local_type_open: u64,
    pub type_sensitive: bool,
    pub local_cache: *const sift_abi::PgNode,
}
pub fn keyed_close_run(
    KeyedCloseRunArgs {
        k,
        shm_active,
        shm_gen,
        shm_expr_open,
        shm_type_open,
        local_expr_open,
        local_type_open,
        type_sensitive,
        local_cache,
    }: KeyedCloseRunArgs,
) -> Result<(), SiftError> {
    if !shm_active {
        let mut ca = CDkArgs {
            k: k.cast(),
            ..CDkArgs::default()
        };
        return keyed_close_fallback(&mut ca);
    }
    if local_cache.is_null() {
        return Ok(());
    }
    let cache = unsafe { &*local_cache.cast::<KeyedLocalCache>() };
    let nnew = cache.new_count();
    if nnew == 0 {
        return Ok(());
    }
    let mut g = CDkArgs {
        k: k.cast(),
        ..CDkArgs::default()
    };
    keyed_publish_guards(&mut g)?;
    if !g.flag_a
        || !can_publish_shm(CanPublishShmArgs {
            has_new: true,
            shm_expr_now: g.u64_a,
            shm_expr_open,
            shm_type_now: g.u64_b,
            shm_type_open,
            local_expr_now: g.u64_c,
            local_expr_open,
            local_type_now: g.pkey.generation,
            local_type_open,
            type_sensitive,
            readable: g.flag_b,
            admit_denied: g.flag_c,
        })
    {
        return Ok(());
    }
    for i in 0..nnew {
        let Some((kbytes, rbytes)) = cache.new_entry(i) else {
            continue;
        };
        let mut buf = [0u8; KEYED_INLINE_CAP];
        let Some((kl, rl, has_row)) = pack_shm_probe_val(kbytes, rbytes, &mut buf) else {
            continue;
        };
        let (pkey, phash) =
            fill_probe_key_via_host(k, shm_gen, kbytes.as_ptr(), kbytes.len() as u32)?;
        let mut pval = CShmKeyedProbeVal {
            key_len: kl,
            row_len: rl,
            has_row,
            pad: [0; 3],
            data: [0; KEYED_INLINE_CAP],
        };
        let total = usize::from(kl) + usize::from(rl);
        for (dst, &src) in pval.data.iter_mut().zip(buf.iter()).take(total) {
            *dst = src as c_char;
        }
        let mut ins = CDkArgs {
            k: k.cast(),
            pkey,
            pval,
            u64_a: phash,
            ..CDkArgs::default()
        };
        keyed_shm_insert(&mut ins)?;
    }
    CDkArgs {
        k: k.cast(),
        ..CDkArgs::default()
    };
    keyed_shm_note_bytes()
}
pub fn keyed_next_run(
    k: *mut sift_abi::PgNode,
    shm_active: bool,
    shm_gen: u64,
    local_cache: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut st = CDkArgs {
        k: k.cast(),
        ..CDkArgs::default()
    };
    keyed_next_start(&mut st)?;
    let mut inner_slot: *mut sift_abi::PgNode = ptr::null_mut();
    loop {
        let mut oa = CDkArgs {
            k: k.cast(),
            ..CDkArgs::default()
        };
        keyed_next_outer(&mut oa)?;
        if !oa.flag_a {
            break;
        }
        let hit = keyed_probe_run(k, oa.ptr_a.cast(), shm_active, shm_gen, local_cache)?;
        if !hit.is_null() {
            inner_slot = hit;
            break;
        }
        if !oa.ptr_b.is_null() {
            inner_slot = oa.ptr_b.cast();
            break;
        }
    }
    let mut fin = CDkArgs {
        k: k.cast(),
        ptr_a: inner_slot.cast(),
        ..CDkArgs::default()
    };
    keyed_next_finish(&mut fin)?;
    Ok(fin.ptr_a.cast())
}
pub fn keyed_fallback_open_run(k: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let mut a = CDkArgs {
        k: k.cast(),
        ..CDkArgs::default()
    };
    keyed_fallback_open(&mut a)?;
    Ok(a.flag_a)
}
