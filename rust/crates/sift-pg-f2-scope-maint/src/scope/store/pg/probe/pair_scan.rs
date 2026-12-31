//! The pairs of two columns of a table, read through one of its indexes.
use super::AttrMeta;
use crate::scope::store::pg::{pg_try_copy, storage};
use crate::scope::store::spool::CollectedCodes;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::ptr::{self, NonNull};
use sift_abi::{HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftKeyMap;
use sift_pg_base::guard::call_host;
use sift_pg_base::pg::guard;
use sift_pg_col::admin::{
    CSiftIxScan, sift_rs_ix_att_pos, sift_rs_ixscan_end, sift_rs_ixscan_init, sift_rs_ixscan_next,
    sift_rs_ixscan_rescan,
};
use sift_pg_sys::pg::{self, ScanKeyData};

/// The key map of a column, none for a column whose values are their own codes.
#[derive(Copy, Clone)]
pub(crate) struct KeyMapRef<'m>(Option<NonNull<CSiftKeyMap>>, PhantomData<&'m CSiftKeyMap>);
impl<'m> KeyMapRef<'m> {
    pub(crate) const NONE: Self = Self(None, PhantomData);

    /// # Safety
    /// The map is null or stays open for `'m`, and nothing else borrows it meanwhile.
    pub(crate) unsafe fn from_raw(map: *mut CSiftKeyMap) -> Self {
        Self(NonNull::new(map), PhantomData)
    }
    pub(crate) fn as_ptr(self) -> *mut CSiftKeyMap {
        self.0.map_or(ptr::null_mut(), NonNull::as_ptr)
    }
    pub(crate) fn is_some(self) -> bool {
        self.0.is_some()
    }
    /// Collects the values without a code from here on, up to [`Self::collected`].
    pub(crate) fn collect(self) -> Result<(), SiftError> {
        let Some(map) = self.0 else { return Ok(()) };
        // SAFETY: the map is open.
        unsafe { pg_try_copy(|| crate::host::sift_keymap_collect_begin(map.as_ptr())) }
    }
    /// Stores the collected values and returns their codes.
    pub(crate) fn collected(self) -> Result<CollectedCodes, SiftError> {
        let Some(map) = self.0 else { return Ok(CollectedCodes(ptr::null_mut())) };
        // SAFETY: the map is open, and the codes become the caller's.
        unsafe { pg_try_copy(|| crate::host::sift_keymap_collect_end(map.as_ptr(), true)) }.map(CollectedCodes)
    }
}

/// A key map whose store stays open for the reads of this value.
struct HeldMap<'m>(KeyMapRef<'m>);
impl<'m> HeldMap<'m> {
    fn hold(map: KeyMapRef<'m>) -> Result<Self, SiftError> {
        if let Some(map) = map.0 {
            // SAFETY: the map is open.
            unsafe { pg_try_copy(|| crate::host::sift_keymap_hold(map.as_ptr())) }?;
        }
        Ok(Self(map))
    }
}
impl Drop for HeldMap<'_> {
    fn drop(&mut self) {
        if let Some(map) = self.0.0 {
            // SAFETY: this value holds the map. An error here comes after the one that ends the read.
            let _ = unsafe { pg_try_copy(|| crate::host::sift_keymap_release(map.as_ptr())) };
        }
    }
}

/// A column of members or keys, whose values are read and searched as codes.
pub(crate) struct KeyColumn<'m> {
    attr: AttrMeta,
    map: HeldMap<'m>,
}
impl<'m> KeyColumn<'m> {
    pub(crate) fn new(rel: &HostRel, attnum: i16, map: KeyMapRef<'m>) -> Result<Self, SiftError> {
        let attr = AttrMeta::of(rel, attnum)?;
        if !attr.byval && !map.is_some() {
            return Err(SiftError::invariant(format!("column {attnum} of a scope relation has no key map")));
        }
        Ok(Self { attr, map: HeldMap::hold(map)? })
    }
    pub(crate) fn attnum(&self) -> i16 {
        self.attr.attnum
    }
    pub(crate) fn map(&self) -> KeyMapRef<'m> {
        self.map.0
    }
    /// # Safety
    /// The datum is a value of this column.
    pub(crate) unsafe fn code(&self, datum: u64) -> Result<i64, SiftError> {
        let mut code = 0;
        // SAFETY: the caller answers for the datum.
        call_host(|err| unsafe {
            storage::sift_f2s_pg_scope_key_code(
                self.map().as_ptr(),
                u64::from(self.attr.typid),
                datum,
                &raw mut code,
                err,
            )
        })?;
        Ok(code)
    }
    fn value(&self, code: i64) -> Result<KeyValue, SiftError> {
        let mut datum = 0;
        // SAFETY: the map is open.
        call_host(|err| unsafe {
            let map = self.map().as_ptr();
            storage::sift_f2s_pg_scope_key_datum(code, map, u64::from(self.attr.typid), &raw mut datum, err)
        })?;
        Ok(KeyValue { datum, allocated: !self.attr.byval })
    }
    fn equality(&self, position: i16) -> Result<ScanKeyData, SiftError> {
        // SAFETY: all zeros is a scan key without a function.
        let mut key: ScanKeyData = unsafe { core::mem::zeroed() };
        call_host(|err| {
            let (typid, collation) = (u64::from(self.attr.typid), u64::from(self.attr.collation));
            // SAFETY: the key is writable.
            unsafe {
                let key = (&raw mut key).cast();
                storage::sift_f2s_pg_scope_key_eq_init(i64::from(position), key, typid, collation, 0, err)
            }
        })?;
        Ok(key)
    }
    /// The function that compares the values of this column.
    pub(crate) fn equality_function(attr: AttrMeta) -> Result<u32, SiftError> {
        let column = KeyColumn { attr, map: HeldMap(KeyMapRef::NONE) };
        Ok(column.equality(1)?.sk_func.fn_oid)
    }
}

/// The value of a code, and its memory.
struct KeyValue {
    datum: u64,
    allocated: bool,
}
impl Drop for KeyValue {
    fn drop(&mut self) {
        if self.allocated && self.datum != 0 {
            // SAFETY: the datum is an allocation of this value.
            unsafe { crate::c::sift_host_free(ptr::with_exposed_provenance_mut::<u8>(self.datum as usize)) };
        }
    }
}
/// An array of values to search at once, and its memory.
struct KeyValues(*mut pg::ArrayType);
impl Drop for KeyValues {
    fn drop(&mut self) {
        // SAFETY: the array is an allocation of this value.
        unsafe { sift_pg_base::guard::free_opt(self.0) };
    }
}
enum SearchArgument {
    One(KeyValue),
    Any(KeyValues),
}
impl SearchArgument {
    fn datum(&self) -> pg::Datum {
        match self {
            Self::One(value) => value.datum as pg::Datum,
            Self::Any(values) => values.0.expose_provenance() as pg::Datum,
        }
    }
}

/// One of the two columns of a [`PairScan`].
#[derive(Copy, Clone, Eq, PartialEq)]
pub(crate) enum Side {
    A,
    B,
}

/// A scan of an index that finds rows by `K` of the two columns. Drop ends it.
pub(crate) struct PairScan<'a, const K: usize> {
    scan: CSiftIxScan,
    a: KeyColumn<'a>,
    b: KeyColumn<'a>,
    /// The columns to search, and the place of each in `keys`, which has the order of the index.
    searched: [(Side, usize); K],
    keys: [ScanKeyData; K],
    arguments: [Option<SearchArgument>; K],
    visits: u64,
    relations: PhantomData<&'a HostRel>,
}
impl<'a, const K: usize> PairScan<'a, K> {
    pub(crate) fn open(
        rel: &'a HostRel,
        index: &'a HostRel,
        snap: &'a HostSnap,
        a: KeyColumn<'a>,
        b: KeyColumn<'a>,
        by: [Side; K],
    ) -> Result<Self, SiftError> {
        let mut positions = [0; K];
        for (position, side) in positions.iter_mut().zip(by) {
            *position = index_position(index, if side == Side::A { &a } else { &b }.attnum())?;
            if *position == 0 {
                return Err(SiftError::invariant("sift: btree missing col"));
            }
        }
        // SAFETY: all zeros is a scan key without a function, and `equality` fills each one.
        let mut keys: [ScanKeyData; K] = unsafe { core::mem::zeroed() };
        let mut searched = [(Side::A, 0); K];
        for i in 0..K {
            let place = positions.iter().filter(|&&other| other < positions[i]).count();
            keys[place] = if by[i] == Side::A { &a } else { &b }.equality(positions[i] as i16)?;
            searched[i] = (by[i], place);
        }
        let mut scan = MaybeUninit::uninit();
        let attributes = [a.attnum(), b.attnum()];
        // SAFETY: both relations and the snapshot are live for `'a`, and the function fills the scan.
        let scan = unsafe {
            sift_rs_ixscan_init(scan.as_mut_ptr(), rel, index.as_ptr().cast(), snap, K as i32, &attributes, 2)?;
            scan.assume_init()
        };
        let arguments = [const { None }; K];
        Ok(Self { scan, a, b, searched, keys, arguments, visits: 0, relations: PhantomData })
    }
    /// The rows with these codes, in the order of the columns given to [`Self::open`].
    pub(crate) fn seek(&mut self, codes: [i64; K]) -> Result<PairRows<'_, 'a, K>, SiftError> {
        let mut arguments = [const { None }; K];
        for ((side, place), code) in self.searched.into_iter().zip(codes) {
            arguments[place] = Some(SearchArgument::One(self.column(side).value(code)?));
        }
        self.search(arguments, 0)
    }
    fn column(&self, side: Side) -> &KeyColumn<'a> {
        if side == Side::A { &self.a } else { &self.b }
    }
    fn search(&mut self, arguments: [Option<SearchArgument>; K], flags: i32) -> Result<PairRows<'_, 'a, K>, SiftError> {
        for (key, argument) in self.keys.iter_mut().zip(arguments.iter().flatten()) {
            key.sk_flags = flags;
            key.sk_argument = argument.datum();
        }
        let keys = if K == 0 { ptr::null_mut() } else { self.keys.as_mut_ptr().cast() };
        // SAFETY: the keys and their arguments are live. The scan reads the arguments until the next search.
        let restarted = unsafe { sift_rs_ixscan_rescan(&raw mut self.scan, keys) };
        self.arguments = arguments;
        restarted?;
        Ok(PairRows(self))
    }
    /// The rows that the scan has read, with those that have a null.
    pub(crate) fn visits(&self) -> u64 {
        self.visits
    }
}
impl<'a> PairScan<'a, 1> {
    /// The rows with any of these codes.
    pub(crate) fn seek_any(&mut self, codes: &[i64]) -> Result<PairRows<'_, 'a, 1>, SiftError> {
        let column = self.column(self.searched[0].0);
        let attr = column.attr;
        let values = codes.iter().map(|&code| column.value(code)).collect::<Result<Vec<_>, _>>()?;
        let mut datums: Vec<pg::Datum> = values.iter().map(|value| value.datum as pg::Datum).collect();
        let (elements, count) = (datums.as_mut_ptr(), datums.len() as i32);
        // SAFETY: the values have the type, the length and the alignment of the column. The array copies them.
        let array = guard(|| unsafe {
            pg::construct_array(elements, count, attr.typid, i32::from(attr.len), attr.byval, attr.align as _)
        })?;
        self.keys[0].sk_subtype = attr.typid;
        self.search([Some(SearchArgument::Any(KeyValues(array)))], pg::SK_SEARCHARRAY as i32)
    }
}
impl<const K: usize> Drop for PairScan<'_, K> {
    fn drop(&mut self) {
        // SAFETY: `open` has filled the scan. An error here comes after the one that ends the read.
        let _ = unsafe { sift_rs_ixscan_end(&raw mut self.scan) };
    }
}

/// The rows that a search has found.
pub(crate) struct PairRows<'s, 'a, const K: usize>(&'s mut PairScan<'a, K>);
impl<'a, const K: usize> PairRows<'_, 'a, K> {
    /// The next row that has a value in both columns.
    pub(crate) fn next(&mut self) -> Result<Option<PairRow<'_, 'a>>, SiftError> {
        let scan = &mut *self.0;
        loop {
            let (mut a, mut b, mut a_null, mut b_null, mut found) = (0, 0, false, false, false);
            // SAFETY: the search has started the scan.
            unsafe {
                sift_rs_ixscan_next(&raw mut scan.scan, &mut a, &mut a_null, &mut b, &mut b_null, &mut found)?;
            }
            if !found {
                return Ok(None);
            }
            sift_pg_base::pg::error::check_interrupts()?;
            scan.visits += 1;
            if !a_null && !b_null {
                return Ok(Some(PairRow { columns: (&scan.a, &scan.b), a: a as u64, b: b as u64 }));
            }
        }
    }
}
/// The current row of a scan. Its codes are found when they are asked for.
pub(crate) struct PairRow<'r, 'a> {
    columns: (&'r KeyColumn<'a>, &'r KeyColumn<'a>),
    a: u64,
    b: u64,
}
impl PairRow<'_, '_> {
    pub(crate) fn a(&self) -> Result<i64, SiftError> {
        // SAFETY: the scan stays on the row while this value lives.
        unsafe { self.columns.0.code(self.a) }
    }
    pub(crate) fn b(&self) -> Result<i64, SiftError> {
        // SAFETY: as in `a`.
        unsafe { self.columns.1.code(self.b) }
    }
}

/// The place of a column in an index, from 1, and 0 for a column that is not in it.
pub(super) fn index_position(index: &HostRel, attnum: i16) -> Result<i32, SiftError> {
    let mut position = 0;
    // SAFETY: the relation is open.
    unsafe { sift_rs_ix_att_pos(index, attnum, &raw mut position) }?;
    Ok(position)
}
