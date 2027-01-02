use crate::common::agg_class_of_oid;
use crate::consts::{SAGG_C_TEXT, SIFT_AGG_MAX_KEYS};
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::group::dist::DistKeyHdr;
use core::ffi::c_void;
use core::mem::offset_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::hash::hash_bytes_seeded;

const HASH_AT: usize = offset_of!(DistKeyHdr, hash);
const PLEN_AT: usize = offset_of!(DistKeyHdr, plen);
const NULLS_AT: usize = offset_of!(DistKeyHdr, nulls);

#[derive(Copy, Clone, Debug)]
enum Key {
    Word,
    Text,
    Generic(u8),
}

/// How a distinct counter hashes and compares the group in front of its keys.
#[derive(Copy, Clone, Debug)]
pub struct GroupKeys {
    generic: *mut c_void,
    kinds: [Key; SIFT_AGG_MAX_KEYS],
    len: usize,
}

impl GroupKeys {
    /// Groups that are equal when their bytes are.
    pub const BYTES: Self = Self { generic: ptr::null_mut(), kinds: [Key::Word; SIFT_AGG_MAX_KEYS], len: 0 };

    /// # Safety
    /// The generic datum comparator and its context must outlive the counters.
    pub(crate) fn for_set(g: &CSiftAggGroup, set: &CAggSet) -> Self {
        if set.nk == 0 || g.gkeys.is_null() {
            return Self::BYTES;
        }
        let mut keys = Self { generic: g.gkeys, len: set.nk as usize, ..Self::BYTES };
        for (kind, &k) in keys.kinds.iter_mut().zip(&set.kidx[..keys.len]) {
            *kind = if unsafe { crate::host::genkeys_sift_agg_genkeys_is(&*g.gkeys, k) } {
                Key::Generic(k as u8)
            } else if agg_class_of_oid(unsafe { (&*g.spec).keys[k as usize].typid }) == SAGG_C_TEXT {
                Key::Text
            } else {
                Key::Word
            };
        }
        keys
    }

    #[inline]
    pub const fn are_bytes(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn stored_hash(&self, key: &[u8]) -> Option<u64> {
        if self.are_bytes() {
            return None;
        }
        let mut hash = [0; 8];
        hash.copy_from_slice(&key[HASH_AT..HASH_AT + 8]);
        Some(u64::from_ne_bytes(hash))
    }

    #[inline]
    pub fn hash(&self, group: &[u8]) -> u64 {
        self.stored_hash(group).unwrap_or_else(|| hash_bytes_seeded(group, 0))
    }

    /// Whether two keys are equal.
    ///
    /// # Safety
    /// Unless the groups are bytes, the set of groups wrote both keys.
    pub fn equal(&self, a: &[u8], b: &[u8]) -> Result<bool, SiftError> {
        if a == b {
            return Ok(true);
        }
        if self.are_bytes() {
            return Ok(false);
        }
        let plen_of =
            |b: &[u8]| u32::from_ne_bytes([b[PLEN_AT], b[PLEN_AT + 1], b[PLEN_AT + 2], b[PLEN_AT + 3]]) as usize;
        let nulls_of = |b: &[u8]| u64::from_ne_bytes(b[NULLS_AT..NULLS_AT + 8].try_into().unwrap_or([0; 8]));
        let (ha_nulls, hb_nulls) = (nulls_of(a), nulls_of(b));
        if ha_nulls != hb_nulls || a[plen_of(a) + 4..] != b[plen_of(b) + 4..] {
            return Ok(false);
        }
        let (mut sa, mut sb) = (&a[size_of::<DistKeyHdr>()..], &b[size_of::<DistKeyHdr>()..]);
        for (i, &kind) in self.kinds[..self.len].iter().enumerate() {
            if ha_nulls & (1 << i) != 0 {
                continue;
            }
            if let Key::Generic(k) = kind {
                if !crate::leaf::direct::try_pg(|| {
                    let mut pa_c = sa.as_ptr().cast();
                    let mut pb_c = sb.as_ptr().cast();
                    let eq = crate::host::sift_agg_genkeys_equal(
                        unsafe { &*self.generic },
                        i32::from(k),
                        &mut pa_c,
                        &mut pb_c,
                    );
                    sa = &sa[pa_c.addr() - sa.as_ptr().addr()..];
                    sb = &sb[pb_c.addr() - sb.as_ptr().addr()..];
                    eq
                })? {
                    return Ok(false);
                }
                continue;
            }
            let len = if matches!(kind, Key::Text) {
                let len = u32::from_ne_bytes([sa[0], sa[1], sa[2], sa[3]]);
                if len != u32::from_ne_bytes([sb[0], sb[1], sb[2], sb[3]]) {
                    return Ok(false);
                }
                4 + len as usize
            } else {
                8
            };
            if sa[..len] != sb[..len] {
                return Ok(false);
            }
            sa = &sa[len..];
            sb = &sb[len..];
        }
        Ok(true)
    }
}
