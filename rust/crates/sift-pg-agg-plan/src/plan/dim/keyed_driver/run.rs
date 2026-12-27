//! State-machine drivers (`open`, `probe`, `next`, `close`) for `dim_cache_keyed_ffi`.

use core::ffi::{c_char, c_void};
use core::ptr;

use sift_agg_vexpr::dim_cache_keyed::{
    KEYED_INLINE_CAP, KeyedLocalCache, can_publish_shm, pack_shm_probe_val, probe_key_hash,
    unpack_shm_probe_val,
};
use sift_host::SiftError;

use crate::guard::opt_slice;
use crate::plan::dim::keyed::dk_host;

use super::{
    CDkArgs, CShmKeyedProbeKey, CShmKeyedProbeVal, CShmKeyedScopeKey, CSiftConnStamp,
    DK_OP_CLOSE_FALLBACK, DK_OP_EXTRACT_KEY, DK_OP_FALLBACK_OPEN, DK_OP_HASH_KEY,
    DK_OP_LOCAL_PROBE_FIND, DK_OP_LOCAL_PROBE_KEEP, DK_OP_NEXT_FINISH, DK_OP_NEXT_OUTER,
    DK_OP_NEXT_START, DK_OP_PUBLISH_GUARDS, DK_OP_READABLE, DK_OP_RUN_INNER, DK_OP_SETUP_SHM_LOCAL,
    DK_OP_SHM_FIND, DK_OP_SHM_INSERT, DK_OP_SHM_LOOKUP, DK_OP_SHM_NOTE_BYTES, DK_OP_SHM_UPSERT,
    DK_OP_STAMP, DK_OP_STORE_HIT, keyed_local_drop,
};

fn store_hit_slot(k: *mut c_void, rbytes: &[u8]) -> Result<*mut c_void, sift_host::SiftError> {
    let mut st = CDkArgs {
        k,
        bytes_a: rbytes.as_ptr(),
        u32_a: rbytes.len() as u32,
        ..CDkArgs::default()
    };
    dk_host(DK_OP_STORE_HIT, &mut st)?;
    Ok(st.ptr_a)
}

fn fill_probe_key_via_host(
    k: *mut c_void,
    generation: u64,
    key_ptr: *const u8,
    klen: u32,
) -> Result<(CShmKeyedProbeKey, u64), sift_host::SiftError> {
    let mut a = CDkArgs {
        k,
        bytes_a: key_ptr,
        u32_a: klen,
        ..CDkArgs::default()
    };
    dk_host(DK_OP_HASH_KEY, &mut a)?;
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

/// Drives `keyed_shm_open` scope lookup + race-retry install + local cache creation.
#[allow(clippy::too_many_arguments)]
pub fn keyed_shm_open_run(
    k: *mut c_void,
    set: u32,
    sk: &CShmKeyedScopeKey,
    cur_expr: u64,
    cur_type: u64,
    type_sensitive: bool,
    limit_bytes: usize,
    g_out: &mut u64,
    st_out: &mut CSiftConnStamp,
    c_out: &mut *mut c_void,
) -> Result<bool, SiftError> {
    let mut a = CDkArgs {
        k,
        u32_a: set,
        skey: *sk,
        u64_a: cur_expr,
        u64_b: cur_type,
        flag_a: type_sensitive,
        ..CDkArgs::default()
    };
    dk_host(DK_OP_SHM_FIND, &mut a)?;
    let mut found_gen = a.u64_c;
    let mut found_stamp = a.stamp;
    let mut readable = false;
    if a.flag_b {
        let mut ra = CDkArgs {
            k,
            stamp: found_stamp,
            ..CDkArgs::default()
        };
        dk_host(DK_OP_READABLE, &mut ra)?;
        readable = ra.flag_b;
    }
    if !readable {
        let mut stale_gen = found_gen;
        let mut sa = CDkArgs {
            k,
            ..CDkArgs::default()
        };
        dk_host(DK_OP_STAMP, &mut sa)?;
        if !sa.flag_b {
            return Ok(false);
        }
        loop {
            let mut ua = CDkArgs {
                k,
                u32_a: set,
                skey: *sk,
                u64_a: cur_expr,
                u64_b: cur_type,
                u64_c: stale_gen,
                flag_a: type_sensitive,
                ..CDkArgs::default()
            };
            dk_host(DK_OP_SHM_UPSERT, &mut ua)?;
            if !ua.flag_b {
                found_gen = ua.u64_c;
                found_stamp = ua.stamp;
                break;
            }
            let mut ra = CDkArgs {
                k,
                stamp: ua.stamp,
                ..CDkArgs::default()
            };
            dk_host(DK_OP_READABLE, &mut ra)?;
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
        k,
        ptr_a: cache,
        ..CDkArgs::default()
    };
    if let Err(e) = dk_host(DK_OP_SETUP_SHM_LOCAL, &mut reg) {
        // SAFETY: registration failed so `cache` is not owned by PG yet.
        unsafe { keyed_local_drop(cache) };
        return Err(e);
    }
    *g_out = found_gen;
    *st_out = found_stamp;
    *c_out = cache;
    Ok(true)
}

fn keyed_probe_run(
    k: *mut c_void,
    outer: *mut c_void,
    shm_active: bool,
    shm_gen: u64,
    local_cache: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut ex = CDkArgs {
            k,
            ptr_a: outer,
            ..CDkArgs::default()
        };
        dk_host(DK_OP_EXTRACT_KEY, &mut ex)?;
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
                    k,
                    pkey,
                    u64_a: phash,
                    ..CDkArgs::default()
                };
                dk_host(DK_OP_SHM_LOOKUP, &mut lu)?;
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
                k,
                bytes_a: key_ptr,
                u32_a: klen,
                ..CDkArgs::default()
            };
            dk_host(DK_OP_LOCAL_PROBE_FIND, &mut lf)?;
            if lf.flag_b {
                return Ok(lf.ptr_a);
            }
        }

        let mut ri = CDkArgs {
            k,
            ..CDkArgs::default()
        };
        dk_host(DK_OP_RUN_INNER, &mut ri)?;
        if shm_active {
            let (cache, kbytes, rbytes) = (
                &mut *local_cache.cast::<KeyedLocalCache>(),
                opt_slice(key_ptr, klen as usize),
                (!ri.bytes_a.is_null()).then(|| opt_slice(ri.bytes_a, ri.u32_a as usize)),
            );
            cache.insert(kbytes, rbytes, true);
        } else if !ri.flag_b {
            let mut kp = CDkArgs {
                k,
                bytes_a: key_ptr,
                u32_a: klen,
                bytes_b: ri.bytes_a,
                u32_b: ri.u32_a,
                ..CDkArgs::default()
            };
            dk_host(DK_OP_LOCAL_PROBE_KEEP, &mut kp)?;
        }
        Ok(ri.ptr_a)
    }
}

/// Drives `keyed_shm_publish` + `sift_dimcache_keyed_close` cleanup.
#[allow(clippy::too_many_arguments)]
pub fn keyed_close_run(
    k: *mut c_void,
    shm_active: bool,
    shm_gen: u64,
    shm_expr_open: u64,
    shm_type_open: u64,
    local_expr_open: u64,
    local_type_open: u64,
    type_sensitive: bool,
    local_cache: *const c_void,
) -> Result<(), SiftError> {
    if !shm_active {
        let mut ca = CDkArgs {
            k,
            ..CDkArgs::default()
        };
        return dk_host(DK_OP_CLOSE_FALLBACK, &mut ca);
    }
    if local_cache.is_null() {
        return Ok(());
    }
    // SAFETY: `local_cache` is a live `KeyedLocalCache`.
    let cache = unsafe { &*local_cache.cast::<KeyedLocalCache>() };
    let nnew = cache.new_count();
    if nnew == 0 {
        return Ok(());
    }
    let mut g = CDkArgs {
        k,
        ..CDkArgs::default()
    };
    dk_host(DK_OP_PUBLISH_GUARDS, &mut g)?;
    if !g.flag_a
        || !can_publish_shm(
            true,
            g.u64_a,
            shm_expr_open,
            g.u64_b,
            shm_type_open,
            g.u64_c,
            local_expr_open,
            g.pkey.generation,
            local_type_open,
            type_sensitive,
            g.flag_b,
            g.flag_c,
        )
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
            k,
            pkey,
            pval,
            u64_a: phash,
            ..CDkArgs::default()
        };
        dk_host(DK_OP_SHM_INSERT, &mut ins)?;
    }
    let mut nb = CDkArgs {
        k,
        ..CDkArgs::default()
    };
    dk_host(DK_OP_SHM_NOTE_BYTES, &mut nb)
}

/// Drives the full `sift_dimcache_keyed_next` loop.
pub fn keyed_next_run(
    k: *mut c_void,
    shm_active: bool,
    shm_gen: u64,
    local_cache: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut st = CDkArgs {
        k,
        ..CDkArgs::default()
    };
    dk_host(DK_OP_NEXT_START, &mut st)?;
    let mut inner_slot: *mut c_void = ptr::null_mut();
    loop {
        let mut oa = CDkArgs {
            k,
            ..CDkArgs::default()
        };
        dk_host(DK_OP_NEXT_OUTER, &mut oa)?;
        if !oa.flag_a {
            break;
        }
        let hit = keyed_probe_run(k, oa.ptr_a, shm_active, shm_gen, local_cache)?;
        if !hit.is_null() {
            inner_slot = hit;
            break;
        }
        if !oa.ptr_b.is_null() {
            inner_slot = oa.ptr_b;
            break;
        }
    }
    let mut fin = CDkArgs {
        k,
        ptr_a: inner_slot,
        ..CDkArgs::default()
    };
    dk_host(DK_OP_NEXT_FINISH, &mut fin)?;
    Ok(fin.ptr_a)
}

/// Drives non-SHM fallback `DimEnt` lookup/pin/invalidation/create in `keyed_open`.
pub fn keyed_fallback_open_run(k: *mut c_void) -> Result<bool, SiftError> {
    let mut a = CDkArgs {
        k,
        ..CDkArgs::default()
    };
    dk_host(DK_OP_FALLBACK_OPEN, &mut a)?;
    Ok(a.flag_a)
}
