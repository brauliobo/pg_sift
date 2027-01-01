use super::{CShmKeyedProbeKey, CShmKeyedProbeVal, CShmKeyedScopeKey, CSiftConnStamp};
use crate::plan::dim::keyed::{
    RsKeyedDim, ShmUpsertResult, keyed_close_fallback, keyed_extract_key, keyed_fallback_open, keyed_hash_key,
    keyed_local_probe_find, keyed_local_probe_keep, keyed_next_finish, keyed_next_outer, keyed_next_start,
    keyed_publish_guards, keyed_readable, keyed_run_inner, keyed_shm_find, keyed_shm_insert, keyed_shm_lookup,
    keyed_shm_note_bytes, keyed_shm_upsert, keyed_stamp, keyed_store_hit,
};
use core::ffi::c_char;
use sift_abi::PgNode;
use sift_agg_vexpr::dim_cache_keyed::{
    CanPublishShmArgs, KEYED_INLINE_CAP, KeyedLocalCache, can_publish_shm, pack_shm_probe_val, probe_key_hash,
    unpack_shm_probe_val,
};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;

fn build_probe_key(generation: u64, kbytes: &[u8]) -> (CShmKeyedProbeKey, u64) {
    let (h1, h2) = keyed_hash_key(kbytes);
    let pkey = CShmKeyedProbeKey { generation, key_h1: h1, key_h2: h2, key_len: kbytes.len() as u32, pad: 0 };
    let phash = probe_key_hash(generation, h1, h2);
    (pkey, phash)
}

pub fn keyed_shm_open_run(
    k: &mut RsKeyedDim<'_>,
    set: u32,
    sk: &CShmKeyedScopeKey,
    cur_expr: u64,
    cur_type: u64,
    type_sensitive: bool,
    limit_bytes: usize,
) -> Result<Option<(u64, CSiftConnStamp, Box<KeyedLocalCache>)>, SiftError> {
    let (mut found_gen, mut found_stamp, readable) = match keyed_shm_find(set, sk, cur_expr, cur_type, type_sensitive)?
    {
        Some((g, st)) => (g, st, keyed_readable(k, &st)?),
        None => (0, CSiftConnStamp::default(), false),
    };
    if !readable {
        let mut stale_gen = found_gen;
        if !keyed_stamp(k)? {
            return Ok(None);
        }
        loop {
            match keyed_shm_upsert(k, set, sk, cur_expr, cur_type, type_sensitive, stale_gen)? {
                Some(ShmUpsertResult::Installed(g, st)) => {
                    found_gen = g;
                    found_stamp = st;
                    break;
                }
                Some(ShmUpsertResult::Raced(g, st)) => {
                    if keyed_readable(k, &st)? {
                        found_gen = g;
                        found_stamp = st;
                        break;
                    }
                    stale_gen = g;
                }
                None => {
                    found_gen = 0;
                    found_stamp = CSiftConnStamp::default();
                    break;
                }
            }
        }
    }
    let cache = Box::new(KeyedLocalCache::new(limit_bytes));
    Ok(Some((found_gen, found_stamp, cache)))
}

fn keyed_probe_run<'a>(
    k: &'a RsKeyedDim<'_>,
    outer: PgRef<'_, PgNode>,
    local_cache: Option<&mut KeyedLocalCache>,
) -> Result<Option<PgRef<'a, PgNode>>, SiftError> {
    let kbytes = keyed_extract_key(k, outer)?;
    let shm_active = k.shm_active;
    if let Some(cache) = local_cache
        && shm_active
    {
        if let Some(hit) = cache.lookup(kbytes) {
            return match hit {
                Some(rbytes) => keyed_store_hit(k, rbytes),
                None => Ok(None),
            };
        }
        if kbytes.len() <= KEYED_INLINE_CAP {
            let (pkey, phash) = build_probe_key(k.shm_gen, kbytes);
            if let Some(pval) = keyed_shm_lookup(&pkey, phash) {
                let bytes: [u8; KEYED_INLINE_CAP] = pval.data.map(|c| c as u8);
                if let Some(row_opt) = unpack_shm_probe_val(kbytes, pval.key_len, pval.row_len, pval.has_row, &bytes) {
                    cache.insert(kbytes, row_opt, false);
                    return match row_opt {
                        Some(rbytes) => keyed_store_hit(k, rbytes),
                        None => Ok(None),
                    };
                }
            }
        }
        let (slot, rbytes, _) = keyed_run_inner(k)?;
        cache.insert(kbytes, rbytes, true);
        return Ok(slot);
    }
    if let Some(hit) = keyed_local_probe_find(k, kbytes)? {
        return Ok(hit);
    }
    let (slot, rbytes, skip_keep) = keyed_run_inner(k)?;
    if !skip_keep {
        keyed_local_probe_keep(k, kbytes, rbytes)?;
    }
    Ok(slot)
}

pub fn keyed_close_run(k: &mut RsKeyedDim<'_>) -> Result<(), SiftError> {
    if !k.shm_active {
        return keyed_close_fallback(k);
    }
    let Some(cache) = &k.local_cache else {
        return Ok(());
    };
    let nnew = cache.new_count();
    if nnew == 0 {
        return Ok(());
    }
    let Some(g) = keyed_publish_guards(k)? else {
        return Ok(());
    };
    if !can_publish_shm(CanPublishShmArgs {
        has_new: true,
        shm_expr_now: g.shm_expr,
        shm_expr_open: k.shm_expr_epoch,
        shm_type_now: g.shm_type,
        shm_type_open: k.shm_type_epoch,
        local_expr_now: g.local_expr,
        local_expr_open: k.t.expr_epoch,
        local_type_now: g.local_type,
        local_type_open: k.t.type_epoch,
        type_sensitive: k.t.type_sensitive,
        readable: g.readable,
        admit_denied: g.admit_denied,
    }) {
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
        let (pkey, phash) = build_probe_key(k.shm_gen, kbytes);
        let mut pval =
            CShmKeyedProbeVal { key_len: kl, row_len: rl, has_row, pad: [0; 3], data: [0; KEYED_INLINE_CAP] };
        let total = usize::from(kl) + usize::from(rl);
        for (dst, &src) in pval.data.iter_mut().zip(buf.iter()).take(total) {
            *dst = src as c_char;
        }
        keyed_shm_insert(&pkey, phash, &pval);
    }
    keyed_shm_note_bytes()
}

pub fn keyed_next_run(
    k: &RsKeyedDim<'_>,
    mut local_cache: Option<&mut KeyedLocalCache>,
) -> Result<Option<core::ptr::NonNull<sift_abi::HostSlot>>, SiftError> {
    keyed_next_start(k)?;
    let mut inner_slot: Option<PgRef<'_, PgNode>> = None;
    while let Some((outer, empty_slot)) = keyed_next_outer(k)? {
        if let Some(hit) = keyed_probe_run(k, outer, local_cache.as_deref_mut())? {
            inner_slot = Some(hit);
            break;
        }
        if let Some(empty) = empty_slot {
            inner_slot = Some(empty);
            break;
        }
    }
    keyed_next_finish(k, inner_slot)
}

pub fn keyed_fallback_open_run(k: &mut RsKeyedDim<'_>) -> Result<bool, SiftError> {
    keyed_fallback_open(k)
}
