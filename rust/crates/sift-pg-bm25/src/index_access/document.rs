use crate::consts::INDEX_MAX_KEYS;
use crate::guard::{opt_cstr_bytes, opt_slice};
use crate::index_access::host::system::{bm25a_max_alloc_size, bm25a_varhdrsz};
use crate::index_access::sqlstate::{PROGRAM_LIMIT_EXCEEDED, UNDEFINED_FUNCTION};
use crate::index_access::stored::{Stored, payload};
use core::cell::UnsafeCell;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::handles::Varlena;
use sift_bm25::SIFT_FIELD_SEP;
use sift_pg_base::pg::{McxtOps, McxtRef, PgError, PgVec, RelFields, guard};
use sift_pg_base::sys::pg::{self, Datum, FmgrInfo, Oid, Relation, varlena};

/// How the text of a key value is made.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum KeyText {
    Stored,
    Jsonb,
    TsVector,
    Output,
}

struct IndexedColumn {
    type_id: Oid,
    collation: Oid,
    text: KeyText,
    output: Option<UnsafeCell<FmgrInfo>>,
    hash: Option<UnsafeCell<FmgrInfo>>,
}

/// The functions that turn the key columns of an open index into its documents.
#[derive(Clone, Copy)]
pub(crate) struct KeyColumns<'a> {
    index: &'a HostRel,
    columns: &'a [IndexedColumn],
    unique: bool,
    nulls_equal: bool,
}

/// The key values of one row.
#[derive(Clone, Copy)]
pub(crate) struct BuildRow<'r> {
    keys: KeyColumns<'r>,
    values: &'r [Datum],
    nulls: &'r [bool],
}

/// A value of a row that is not null.
#[derive(Clone, Copy)]
pub(crate) struct IndexedValue<'r> {
    column: &'r IndexedColumn,
    value: Datum,
}

/// The text that the index holds for a row.
#[derive(Clone, Copy)]
pub(crate) struct Document<'c> {
    text: *mut varlena,
    context: McxtRef<'c>,
}

fn function(fill: impl FnOnce(*mut FmgrInfo)) -> UnsafeCell<FmgrInfo> {
    let info = UnsafeCell::new(FmgrInfo {
        fn_addr: None,
        fn_oid: pg::InvalidOid,
        fn_nargs: 0,
        fn_strict: false,
        fn_retset: false,
        fn_stats: 0,
        fn_extra: ptr::null_mut(),
        fn_mcxt: ptr::null_mut(),
        fn_expr: ptr::null_mut(),
    });
    fill(info.get());
    info
}

impl IndexedColumn {
    /// # Safety
    /// `index` must be open with a key column at `position`. Can raise an error.
    unsafe fn open(index: Relation, position: usize, unique: bool, cx: McxtRef<'_>) -> Self {
        let cx = cx.as_ptr().cast();
        // SAFETY: the caller names a key column of an open index, and the lookups fill what they are given.
        unsafe {
            let type_id = (*pg::TupleDescAttr((*index).rd_att, position)).atttypid;
            let (mut output, mut varlena) = (0, false);
            if !matches!(type_id, pg::TEXTOID | pg::VARCHAROID) {
                pg::getTypeOutputInfo(type_id, &raw mut output, &raw mut varlena);
            }
            let hash = unique
                .then(|| pg::lookup_type_cache(type_id, pg::TYPECACHE_HASH_EXTENDED_PROC_FINFO))
                .filter(|entry| (**entry).hash_extended_proc != 0);
            Self {
                type_id,
                collation: *(*index).rd_indcollation.add(position),
                text: match output {
                    0 | pg::F_TEXTOUT | pg::F_VARCHAROUT => KeyText::Stored,
                    pg::F_JSONB_OUT => KeyText::Jsonb,
                    pg::F_TSVECTOROUT => KeyText::TsVector,
                    _ => KeyText::Output,
                },
                output: (output != 0).then(|| function(|info| pg::fmgr_info_cxt(output, info, cx))),
                hash: hash.map(|entry| {
                    function(|info| pg::fmgr_info_copy(info, &raw mut (*entry).hash_extended_proc_finfo, cx))
                }),
            }
        }
    }
}

impl<'a> KeyColumns<'a> {
    pub(crate) fn open(index: &'a HostRel, cx: McxtRef<'a>) -> Result<Self, PgError> {
        let rel: Relation = index.as_ptr().cast();
        // SAFETY: `index` is open; validate `rd_index`, `rd_att`, and `natts` before reading key metadata.
        let (unique, nulls_equal, count) = unsafe {
            let Some(form) = (*rel).rd_index.as_ref() else {
                return Err(sift_host::SiftError::invariant("sift: relation is not an index").into());
            };
            let count = form.indnkeyatts.max(0) as usize;
            let Some(desc) = (*rel).rd_att.as_ref() else {
                return Err(sift_host::SiftError::invariant("sift: index has no tuple descriptor").into());
            };
            if count > desc.natts.max(0) as usize || (count > 0 && (*rel).rd_indcollation.is_null()) {
                return Err(sift_host::SiftError::invariant("sift: invalid index key metadata").into());
            }
            (form.indisunique, form.indnullsnotdistinct, count)
        };
        let mut columns = PgVec::with_capacity_in(cx, count)?;
        // SAFETY: the positions are validated key columns of the open index.
        guard(|| (0..count).try_for_each(|k| columns.push(unsafe { IndexedColumn::open(rel, k, unique, cx) })))??;
        Ok(Self { index, columns: columns.into_slice()?.leak(), unique, nulls_equal })
    }

    pub(crate) fn len(self) -> usize {
        self.columns.len()
    }

    /// # Safety
    /// `values` and `nulls` must hold one entry for each key column, and a value that is not null must
    /// be a value of the type of its column. All of it must live for `'r`.
    pub(crate) unsafe fn row<'r>(self, values: *const Datum, nulls: *const bool) -> BuildRow<'r>
    where
        'a: 'r,
    {
        let count = self.columns.len();
        // SAFETY: the caller passes arrays of this length.
        let (values, nulls) = unsafe { (opt_slice(values, count), opt_slice(nulls, count)) };
        BuildRow { keys: self, values, nulls }
    }
}

impl<'r> BuildRow<'r> {
    /// The key values in the order of the columns, `None` for a null.
    pub(crate) fn keys(self) -> impl Iterator<Item = Option<IndexedValue<'r>>> {
        let values = self.values.iter().zip(self.nulls);
        self.keys
            .columns
            .iter()
            .zip(values)
            .map(|(column, (&value, &null))| (!null).then_some(IndexedValue { column, value }))
    }

    /// The value of an index with one key column.
    pub(crate) fn only_key(self) -> Option<IndexedValue<'r>> {
        if self.values.len() == 1 { self.keys().next().flatten() } else { None }
    }

    /// Tells if the index holds the row: a row of nulls has no document, unless it must be found as a duplicate.
    pub(crate) fn is_indexed(self) -> bool {
        self.nulls.iter().any(|null| !null) || self.keys.unique && self.keys.nulls_equal
    }

    fn needs_conversion(self) -> bool {
        self.keys().flatten().any(|key| key.column.output.is_some())
    }

    pub(crate) fn stored_allocation(self) -> Result<Option<usize>, sift_host::SiftError> {
        use crate::index_access::requests::{DocumentSizes, Request};
        if self.needs_conversion() {
            return Ok(None);
        }
        let mut sizes = [0usize; INDEX_MAX_KEYS];
        let mut toasted = [0usize; INDEX_MAX_KEYS];
        let mut packed = [false; INDEX_MAX_KEYS];
        // SAFETY: the row belongs to this index and every non-null key is stored as varlena.
        let a = unsafe {
            DocumentSizes {
                index: self.keys.index.as_ptr(),
                values: self.values.as_ptr().cast_mut().cast(),
                nulls: self.nulls.as_ptr().cast_mut(),
                sizes: sizes.as_mut_ptr().cast(),
                columns: toasted.as_mut_ptr().cast(),
                output: packed.as_mut_ptr().cast(),
                ..Default::default()
            }
            .invoke()
        }?;
        let n = a.count as usize;
        Ok(Some(sift_bm25::build_plan::estimate_doc_alloc_bytes(
            self.keys.len(),
            &sizes[..n],
            &toasted[..n],
            &packed[..n],
            bm25a_varhdrsz(),
            crate::index_access::host::system::bm25a_alloc_small_max(),
        )))
    }

    /// The document of the row, made in `cx`, or the stored text itself when nothing had to be done to it.
    pub(crate) fn document<'c>(self, cx: McxtRef<'c>) -> Result<Option<Document<'c>>, PgError>
    where
        'r: 'c,
    {
        if !self.is_indexed() {
            return Ok(None);
        }
        let text = cx.switch(|| match self.only_key() {
            // SAFETY: the guard catches what the conversion raises.
            Some(key) => guard(|| unsafe { key.text() }),
            None => self.joined(cx),
        })?;
        Ok(Some(Document { text, context: cx }))
    }

    fn joined(self, cx: McxtRef<'_>) -> Result<*mut varlena, PgError> {
        let limit = bm25a_max_alloc_size() - bm25a_varhdrsz();
        let mut texts = [ptr::null_mut::<varlena>(); INDEX_MAX_KEYS];
        // SAFETY: every text is a detoasted value, and the new chunk has room for all of them.
        let joined = guard(|| unsafe {
            let mut length = self.values.len().saturating_sub(1);
            for (text, key) in texts.iter_mut().zip(self.keys()) {
                if let Some(key) = key {
                    *text = key.text();
                    length += pg::VARSIZE_ANY_EXHDR(text.cast());
                }
            }
            if length > limit {
                return Err(length);
            }
            let size = bm25a_varhdrsz() + length;
            let document = pg::MemoryContextAlloc(cx.as_ptr().cast(), size).cast::<varlena>();
            document.cast::<u32>().write((size as u32) << 2);
            let mut end = pg::VARDATA_ANY(document.cast()).cast_mut().cast::<u8>();
            for (k, (&text, &value)) in texts.iter().zip(self.values).enumerate() {
                if k > 0 {
                    end.write(SIFT_FIELD_SEP);
                    end = end.add(1);
                }
                if text.is_null() {
                    continue;
                }
                let length = pg::VARSIZE_ANY_EXHDR(text.cast());
                end.copy_from_nonoverlapping(pg::VARDATA_ANY(text.cast()).cast(), length);
                end = end.add(length);
                if text.addr() != value {
                    pg::pfree(text.cast());
                }
            }
            Ok(document)
        })?;
        joined.map_err(|length| self.too_long(length, limit))
    }

    #[cold]
    fn too_long(self, length: usize, limit: usize) -> PgError {
        let name = self.keys.index.name();
        let (needed, held) = (length / 1024, limit / 1024);
        PgError::new(
            PROGRAM_LIMIT_EXCEEDED,
            format!("the document of a row of index \"{name}\" needs {needed} kB, more than a text holds ({held} kB)"),
        )
        .hint("Index fewer or shorter columns.")
    }

    /// The hash that finds other rows with the same key values, or `None` when none can conflict with it.
    pub(crate) fn unique_key(self) -> Result<Option<u64>, PgError> {
        if !self.keys.unique || !self.keys.nulls_equal && self.nulls.contains(&true) {
            return Ok(None);
        }
        let hashed = guard(|| {
            self.keys().try_fold(0u64, |seed, key| match key {
                None => Ok(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1)),
                // SAFETY: the guard catches what the hash function raises.
                Some(key) => unsafe { key.hash(seed) }.ok_or(key.column.type_id),
            })
        })?;
        hashed.map(Some).map_err(no_hash)
    }
}

#[cold]
fn no_hash(type_id: Oid) -> PgError {
    // SAFETY: the name is a string in the current context.
    match guard(|| unsafe { opt_cstr_bytes(pg::format_type_be(type_id)) }) {
        Err(error) => error,
        Ok(name) => PgError::new(
            UNDEFINED_FUNCTION,
            format!("could not identify a hash function for type {}", String::from_utf8_lossy(name)),
        )
        .hint("A UNIQUE sift index needs key columns of types that have a hash operator class."),
    }
}

impl<'r> IndexedValue<'r> {
    pub(crate) fn text_kind(self) -> KeyText {
        self.column.text
    }

    /// How the row holds the value, or `None` when it is no text, jsonb or tsvector.
    pub(crate) fn stored(self) -> Option<Stored<'r>> {
        // SAFETY: `row` promised a value of the column, and these types have a variable length.
        (self.column.text != KeyText::Output).then(|| unsafe { Stored::of(pg::DatumGetPointer(self.value)) }).flatten()
    }

    /// The text of the value in the current context, or the value itself.
    ///
    /// # Safety
    /// Can raise an error.
    unsafe fn text(self) -> *mut varlena {
        // SAFETY: `row` promised a value of the column, whose output function returns a new string.
        unsafe {
            let Some(output) = &self.column.output else {
                return pg::pg_detoast_datum_packed(pg::DatumGetPointer(self.value));
            };
            let string = pg::OutputFunctionCall(output.get(), self.value);
            let text = pg::cstring_to_text(string);
            pg::pfree(string.cast());
            text
        }
    }

    /// What the output function of the type writes, and the bytes that it takes in `scratch`.
    pub(crate) fn output<'s>(self, scratch: McxtRef<'s>) -> Result<(&'s [u8], usize), PgError> {
        let Some(output) = &self.column.output else {
            return Err(sift_host::SiftError::invariant("a stored text has no output function").into());
        };
        // SAFETY: as in `text`.
        scratch.switch(|| {
            guard(|| unsafe {
                let string = pg::OutputFunctionCall(output.get(), self.value);
                (opt_cstr_bytes(string), pg::GetMemoryChunkSpace(string.cast()))
            })
        })
    }

    /// # Safety
    /// Can raise an error.
    unsafe fn hash(self, seed: u64) -> Option<u64> {
        let hash = self.column.hash.as_ref()?;
        // SAFETY: `row` promised a value of the column.
        Some(unsafe { pg::FunctionCall2Coll(hash.get(), self.column.collation, self.value, seed as Datum) } as u64)
    }
}

impl<'c> Document<'c> {
    pub(crate) fn bytes(self) -> &'c [u8] {
        // SAFETY: the text is detoasted and lives for `'c`.
        unsafe { payload(self.text.cast()) }
    }

    pub(crate) fn context(self) -> McxtRef<'c> {
        self.context
    }

    pub(crate) fn as_ptr(self) -> *mut Varlena {
        self.text.cast()
    }
}
