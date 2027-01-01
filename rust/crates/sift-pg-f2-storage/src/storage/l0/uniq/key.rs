//! The key of a unique index: how its columns are compared, hashed and searched.

use crate::f2::storage::l0::uniq::{CRelFileLocator, CUniqKey};
use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use sift_abi::HostRel;
use sift_abi::pg::{INVALID_OID, NUMERICOID, TEXTOID, VARCHAROID};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtRef, RelFields as _, guard};
use sift_pg_sys::pg::{self, Datum, FmgrInfo, ScanKeyData};

const LOOKUP: i32 = pg::TYPECACHE_LT_OPR
    | pg::TYPECACHE_EQ_OPR_FINFO
    | pg::TYPECACHE_HASH_PROC_FINFO
    | pg::TYPECACHE_HASH_EXTENDED_PROC_FINFO;

#[derive(Debug)]
struct UniqueColumn {
    /// The column of the table, or 0 for an expression.
    attno: i16,
    type_id: u32,
    collation: u32,
    less: u32,
    /// 0 when equal values can differ in their bytes.
    len: i16,
    by_value: bool,
    equal: UnsafeCell<FmgrInfo>,
    hash: UnsafeCell<FmgrInfo>,
    hash_extended: UnsafeCell<FmgrInfo>,
}

#[derive(Debug)]
pub(super) struct UniqueKey {
    columns: Vec<UniqueColumn>,
    nulls_not_distinct: bool,
}

/// The key of one row.
#[derive(Clone, Copy)]
pub(super) struct UniqueKeyValues<'a> {
    key: &'a UniqueKey,
    values: &'a [Datum],
    nulls: &'a [bool],
}

/// The conditions of an index scan for one key.
pub(super) struct UniqueScanKeys<'a> {
    keys: Vec<MaybeUninit<ScanKeyData>>,
    values: PhantomData<UniqueKeyValues<'a>>,
}

impl UniqueColumn {
    /// # Safety
    /// As [`UniqueKey::new`].
    unsafe fn new(index: &HostRel, at: usize, memory: McxtRef<'_>) -> Result<Self, SiftError> {
        let (Some(column), Some(key)) = (index.column(at), index.index_key(at)) else {
            return Err(SiftError::invariant(format!("the index has no key column {at}")));
        };
        // SAFETY: both functions take any type and raise for one that does not exist. The entry is copied.
        let (base, found) = guard(|| unsafe {
            let base = pg::getBaseType(column.type_id);
            (base, pg::lookup_type_cache(base, LOOKUP as i32).read())
        })?;
        let own = |from: FmgrInfo| match from.fn_addr {
            Some(_) => {
                let to = FmgrInfo { fn_mcxt: memory.as_ptr().cast(), fn_extra: core::ptr::null_mut(), ..from };
                Ok(UnsafeCell::new(to))
            }
            None => Err(SiftError::invariant(format!("type {base} has no equality or no hash"))),
        };
        Ok(Self {
            attno: key.attno,
            type_id: if base == VARCHAROID { TEXTOID } else { base },
            collation: key.collation,
            less: found.lt_opr,
            len: if base == NUMERICOID { 0 } else { column.len },
            by_value: column.by_value,
            equal: own(found.eq_opr_finfo)?,
            hash: own(found.hash_proc_finfo)?,
            hash_extended: own(found.hash_extended_proc_finfo)?,
        })
    }

    /// The bytes of a value when they decide alone whether it equals another one.
    ///
    /// # Safety
    /// The value is of the type of this column.
    unsafe fn stored<'v>(&self, value: &'v Datum, only: bool) -> Option<&'v [u8]> {
        match usize::try_from(self.len) {
            Ok(0) => None,
            // SAFETY: a datum has 8 bytes, and the first ones hold a value that is passed in it.
            Ok(len) if self.by_value => {
                unsafe { opt_slice((&raw const *value).cast::<u8>(), size_of::<Datum>()) }.get(..len)
            }
            // SAFETY: any other value of a fixed length is a pointer to that many bytes.
            Ok(len) => Some(unsafe { opt_slice(*value as *const u8, len) }),
            // SAFETY: a negative length means a value of variable length.
            Err(_) if only => unsafe { inline_varlena(*value) },
            Err(_) => None,
        }
    }
}

/// The bytes of a value of variable length that lies whole and uncompressed in memory.
///
/// # Safety
/// `datum` points to a value of variable length that lives for `'a`.
unsafe fn inline_varlena<'a>(datum: Datum) -> Option<&'a [u8]> {
    let p = datum as *const u8;
    // SAFETY: the first byte tells how long the header is, and the header how long the value is.
    unsafe {
        let (header, len) = match *p {
            1 => return None,
            short if short & 1 != 0 => (1, usize::from(short >> 1)),
            packed if packed & 2 != 0 => return None,
            _ => (4, (p.cast::<u32>().read_unaligned() >> 2) as usize),
        };
        Some(opt_slice(p.add(header), len - header))
    }
}

impl UniqueKey {
    /// # Safety
    /// `memory` lives at least as long as the key is used. The functions of the key keep their state there.
    pub(super) unsafe fn new(index: &HostRel, memory: McxtRef<'_>) -> Result<Self, SiftError> {
        let Some(shape) = index.index() else { return Err(SiftError::invariant("a table has no unique key")) };
        // SAFETY: the caller upholds the same contract.
        let columns =
            (0..shape.keys).map(|at| unsafe { UniqueColumn::new(index, at, memory) }).collect::<Result<_, _>>()?;
        Ok(Self { columns, nulls_not_distinct: shape.nulls_not_distinct })
    }

    pub(super) fn values_are_free(&self, nulls: &[bool]) -> bool {
        !self.nulls_not_distinct && nulls.contains(&true)
    }
    pub(super) const fn len(&self) -> usize {
        self.columns.len()
    }

    pub(super) fn attnos(&self) -> impl Iterator<Item = i16> {
        self.columns.iter().map(|c| c.attno)
    }

    /// The operator and the collation that sort each column.
    pub(super) fn order(&self) -> impl Iterator<Item = (u32, u32)> {
        self.columns.iter().map(|c| (c.less, c.collation))
    }

    /// # Safety
    /// Both arrays have an entry for each column of the key. A value that is not null is of the type of its
    /// column and lives for `'a`.
    pub(super) unsafe fn values<'a>(&'a self, values: &'a [Datum], nulls: &'a [bool]) -> UniqueKeyValues<'a> {
        UniqueKeyValues { key: self, values: &values[..self.len()], nulls: &nulls[..self.len()] }
    }
}

impl<'a> UniqueKeyValues<'a> {
    pub(super) const fn values(&self) -> &'a [Datum] {
        self.values
    }

    pub(super) const fn nulls(&self) -> &'a [bool] {
        self.nulls
    }

    /// Whether a null in the key makes it differ from every other one.
    pub(super) fn is_free(&self) -> bool {
        self.key.values_are_free(self.nulls)
    }

    fn columns(&self) -> impl Iterator<Item = (&'a UniqueColumn, Option<&'a Datum>)> + use<'a> {
        let Self { key, values, nulls } = *self;
        key.columns.iter().zip(values).zip(nulls).map(|((column, value), null)| (column, (!null).then_some(value)))
    }

    pub(super) fn equals(&self, other: &UniqueKeyValues<'_>) -> Result<bool, SiftError> {
        if !core::ptr::eq(self.key, other.key) {
            return Err(SiftError::invariant("two rows are compared by the keys of different indexes"));
        }
        // SAFETY: the values are of the types that the functions take, and nothing here needs a drop.
        Ok(guard(|| unsafe {
            for ((column, a), (_, b)) in self.columns().zip(other.columns()) {
                let same = match (a, b) {
                    (Some(a), Some(b)) => {
                        pg::FunctionCall2Coll(column.equal.get(), column.collation, *a, *b) as u8 != 0
                    }
                    (a, b) => a.is_none() && b.is_none(),
                };
                if !same {
                    return false;
                }
            }
            true
        })?)
    }

    pub(super) fn hash(&self) -> Result<u32, SiftError> {
        // SAFETY: as in `equals`.
        Ok(guard(|| unsafe {
            let mut hash = 0u32;
            for (column, value) in self.columns() {
                if let Some(&value) = value {
                    let one = pg::FunctionCall1Coll(column.hash.get(), column.collation, value) as u32;
                    let mixed = one.wrapping_add(0x9e37_79b9).wrapping_add(hash << 6).wrapping_add(hash >> 2);
                    hash ^= mixed;
                }
            }
            hash
        })?)
    }

    /// The key as the registry of running transactions keeps it.
    pub(super) fn registered(&self, locator: CRelFileLocator, hash: u32) -> Result<CUniqKey, SiftError> {
        let mut hashes = [0u64; pg::INDEX_MAX_KEYS as usize];
        let to = &mut hashes;
        // SAFETY: as in `equals`. The second argument is the seed.
        guard(|| unsafe {
            for (to, (column, value)) in to.iter_mut().zip(self.columns()) {
                if let Some(&value) = value {
                    *to = pg::FunctionCall2Coll(column.hash_extended.get(), column.collation, value, 0) as u64;
                }
            }
        })?;
        let mut kept = CUniqKey::new(locator, hash);
        for ((column, value), hash) in self.columns().zip(hashes) {
            // SAFETY: the value is of the type of its column.
            kept.add(hash, value.and_then(|value| unsafe { column.stored(value, self.key.len() == 1) }));
        }
        Ok(kept)
    }

    /// What the filters keep of the key, or 0 when it differs from every other one.
    pub(super) fn fingerprint(&self) -> Result<u64, SiftError> {
        if self.is_free() { Ok(0) } else { Ok(self.registered(CRelFileLocator::default(), 0)?.fp64) }
    }

    pub(super) fn scan_keys(&self) -> Result<UniqueScanKeys<'a>, SiftError> {
        let mut keys = vec![MaybeUninit::uninit(); self.key.len()];
        let to = &mut keys[..];
        // SAFETY: the function fills the whole entry. The equality function was looked up for this type.
        guard(|| unsafe {
            for ((at, to), (column, value)) in (1..).zip(to).zip(self.columns()) {
                let (flags, value, equal) = match value {
                    Some(&value) => (0, value, (*column.equal.get()).fn_oid),
                    None => (pg::SK_ISNULL | pg::SK_SEARCHNULL, 0, INVALID_OID),
                };
                let strategy = pg::BTEqualStrategyNumber as u16;
                let (kind, order) = (column.type_id, column.collation);
                pg::ScanKeyEntryInitialize(to.as_mut_ptr(), flags as i32, at, strategy, kind, order, equal, value);
            }
        })?;
        Ok(UniqueScanKeys { keys, values: PhantomData })
    }
}

impl UniqueScanKeys<'_> {
    pub(super) const fn len(&self) -> usize {
        self.keys.len()
    }

    pub(super) fn entries(&self) -> &[ScanKeyData] {
        unsafe { sift_pg_base::guard::opt_slice(self.keys.as_ptr().cast(), self.keys.len()) }
    }
}
