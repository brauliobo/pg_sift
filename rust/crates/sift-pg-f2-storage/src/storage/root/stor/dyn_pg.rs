use crate::f2::consts::{RELKIND_INDEX, RELKIND_RELATION, SIFT_AM_COL};
use crate::f2::storage::abi::base::CGranuleDesc;
use crate::f2::storage::abi::consts::SEC_SCHEMA;
use crate::f2::storage::abi::granule::{CExcReader, CGranuleView, CStrCell};
use crate::f2::storage::abi::structs::CSiftColSchema;
use crate::f2::storage::granule::core::{
    sift_exc_reader_close, sift_rs_granule_chunk_len, sift_rs_granule_exc_payload_in, sift_rs_granule_f8,
    sift_rs_granule_ints, sift_rs_granule_open, sift_rs_granule_open_part, sift_rs_granule_strs_range,
    sift_rs_granule_tags,
};
use crate::f2::storage::granule::part::write_abi::{CPartIn, CSecInput};
use crate::f2::storage::part::base::format_abi::CDynProbe;
use crate::f2::storage::root::stor::{PartitionTier, StorageMetadata};
use crate::f2::storage::store::store_open_impl;
use crate::host::sift_rs_tbl_f2_schema_identities;
use core::ffi::{CStr, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::col::{
    SIFT_COLK_GROUP, SIFT_COLS_STR, SIFT_COLT_BOOL, SIFT_COLTAG_JNULL, SIFT_COLTAG_OBJECT, SIFT_COLTAG_WIDE_BLOB,
};
use sift_abi::pg::JSONBOID;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::server::pg_detoast_datum_packed;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_base::zero::FromZeros;
use sift_shred::dyn_jsonb::DynBuilder;
use sift_shred::jsonb::JsonbContainer;
pub unsafe fn sift_r3_dyn_probe_rel_try(
    rel: &HostRel,
    pin: &CPartIn,
    secs: &[CSecInput],
    out: &mut CDynProbe,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = CDynProbe::default();
        let open = rel;
        let kind = i32::from(open.kind());
        let is_index = kind == RELKIND_INDEX;
        let mut chk = StorageMetadata { kind: 9, mode: 0, relation: rel.as_ptr(), ..Default::default() };
        chk.inspect();
        let mut idx_chk = StorageMetadata { kind: 5, mode: 5, relation: rel.as_ptr(), ..Default::default() };
        idx_chk.inspect();
        if is_index {
            if idx_chk.mode == 0 {
                return Ok(());
            }
        } else if kind != RELKIND_RELATION || chk.detail == 0 {
            return Ok(());
        }
        let store = store_open_impl(rel)?.as_ptr();
        if store.is_null() {
            return Ok(());
        }
        let s0 = &*store;
        let o = &mut *out;
        o.is_index = is_index;
        o.store = store.cast();
        o.has_wide_blob_reader = !s0.host.is_null() && (*s0.host).read_wide_blob.is_some();
        let td_natts = open.column_count() as i32;
        let store_natts = s0.natts;
        let store_ncols = s0.ncols;
        let pin_ncols = i32::from(pin.ncols);
        let kinds = s0.kinds;
        if is_index {
            let ncols = store_ncols.min(pin_ncols);
            let schema_ptr = s0.schema.cast::<CSiftColSchema>();
            if s0.host.is_null() || (*s0.host).am_kind as u32 != SIFT_AM_COL as u32 || schema_ptr.is_null() {
                return Ok(());
            }
            let schema = &*schema_ptr;
            for a in 1..=td_natts.min(store_natts) {
                let Some(col) = open.column(a as usize - 1).filter(|c| !c.dropped && c.type_id == JSONBOID) else {
                    continue;
                };
                let attname = col.name();
                let mut gcol = -1i32;
                for (c, d) in
                    { sift_pg_base::guard::opt_slice(schema.cols_ptr(), ncols.max(0) as usize) }.iter().enumerate()
                {
                    if i32::from(d.attno) == a && d.kind == SIFT_COLK_GROUP && d.parent < 0 && !d.path.is_null() {
                        let pb = { CStr::from_ptr(d.path) }.to_bytes();
                        if pb.starts_with(attname) && &pb[attname.len()..] == b".*" {
                            gcol = c as i32;
                            break;
                        }
                    }
                }
                if gcol < 0 || { *kinds.add(gcol as usize) } != SIFT_CELL_INT as i32 {
                    continue;
                }
                let mut kcol = -1i32;
                let mut vcol = -1i32;
                let mut nvals = 0i32;
                for (c, d) in
                    { sift_pg_base::guard::opt_slice(schema.cols_ptr(), ncols.max(0) as usize) }.iter().enumerate()
                {
                    if i32::from(d.parent) != gcol {
                        continue;
                    }
                    let is_key = d.store == SIFT_COLS_STR && !d.path.is_null() && { CStr::from_ptr(d.path) }
                        .to_bytes()
                        .windows(4)
                        .any(|w| w == b"#key");
                    if is_key {
                        kcol = c as i32;
                    } else {
                        vcol = c as i32;
                        nvals += 1;
                    }
                }
                if kcol < 0 || vcol < 0 || nvals != 1 || { *kinds.add(kcol as usize) } != SIFT_CELL_STR as i32 {
                    continue;
                }
                let vk = { *kinds.add(vcol as usize) } as u32;
                if vk != SIFT_CELL_INT && vk != SIFT_CELL_F8 && vk != SIFT_CELL_STR {
                    continue;
                }
                o.ok = true;
                o.jsonb_att = a;
                o.group_col = gcol;
                o.key_col = kcol;
                o.val_col = vcol;
                o.val_kind = vk as i32;
                o.val_is_bool = { (schema.cols()[vcol as usize]).r#type } == SIFT_COLT_BOOL;
                break;
            }
        } else {
            let path_first = s0.path_first;
            let att_first = s0.att_first;
            let mut jsonb_att = 0i32;
            for a in 1..=td_natts.min(store_natts) {
                let is_jsonb = open.column(a as usize - 1).is_some_and(|c| !c.dropped && c.type_id == JSONBOID);
                if is_jsonb && (path_first.is_null() || { *path_first.add(a as usize) } < 0) {
                    jsonb_att = a;
                    break;
                }
            }
            if jsonb_att == 0 {
                return Ok(());
            }
            let mut jsonb_col = *att_first.add(jsonb_att as usize);
            let mut schema_sec: Option<&CSecInput> = None;
            for s in secs {
                if s.tag == SEC_SCHEMA {
                    schema_sec = Some(s);
                    break;
                }
            }
            if let Some(ss) = schema_sec
                && ss.fill.is_none()
                && !ss.data.is_null()
                && ss.len >= 4
            {
                if let Some(ids) =
                    sift_rs_tbl_f2_schema_identities(sift_pg_base::guard::opt_slice(ss.data.cast(), ss.len as usize))?
                {
                    jsonb_col = -1;
                    for (p, id) in ids.iter().take(pin_ncols.max(0) as usize).enumerate() {
                        if i32::from(id.attnum) == jsonb_att
                            && id.path_hash16 == 0
                            && u32::from(id.phys_kind) == SIFT_CELL_STR
                        {
                            jsonb_col = p as i32;
                            break;
                        }
                    }
                }
            } else if jsonb_col < 0 || jsonb_col >= store_ncols || { *kinds.add(jsonb_col as usize) }
                != SIFT_CELL_STR as i32
            {
                return Ok(());
            }
            if jsonb_col < 0 || jsonb_col >= pin_ncols {
                return Ok(());
            }
            o.ok = true;
            o.jsonb_att = jsonb_att;
            o.jsonb_col = jsonb_col;
        }
        Ok(())
    }
}
/// The bytes of a stored value.
enum Stored<'a> {
    Plain(&'a [u8]),
    Toasted(&'a [u8]),
}

/// The header of a pointer to a value in a TOAST table (`VARTAG_ONDISK`), and the size of the pointer with it.
const TOAST_POINTER: ([u8; 2], usize) = ([1, 18], 18);

/// Splits off the length header. `None` when the value is cut off.
fn parse_stored(bytes: &[u8]) -> Option<Stored<'_>> {
    let first = *bytes.first()?;
    if bytes.starts_with(&TOAST_POINTER.0) {
        return bytes.get(..TOAST_POINTER.1).map(Stored::Toasted);
    }
    if first & 1 != 0 {
        return bytes.get(1..usize::from(first >> 1)).map(Stored::Plain);
    }
    let size = u32::from_ne_bytes(*bytes.first_chunk()?) >> 2;
    let stored = bytes.get(..size as usize)?;
    if first & 2 != 0 { Some(Stored::Toasted(stored)) } else { stored.get(4..).map(Stored::Plain) }
}

/// The value at `value` with its length header.
///
/// # Safety
/// `value` is a value in memory that lives for `'a`.
unsafe fn varlena_bytes<'a>(datum: sift_pg_base::pg::borrow::PgRef<'a, u8>) -> &'a [u8] {
    let value = datum.as_ptr().cast::<u8>();
    unsafe {
        let size = match *value {
            1 => 1,
            short if short & 1 != 0 => usize::from(short >> 1),
            _ => (value.cast::<u32>().read_unaligned() >> 2) as usize,
        };
        opt_slice(value, size)
    }
}

/// Reads a stored JSON value. `None` when it is not whole.
fn stored_json<'a>(cx: McxtRef<'a>, bytes: &'a [u8]) -> Result<Option<JsonbContainer<'a>>, SiftError> {
    let plain = match parse_stored(bytes) {
        Some(Stored::Plain(plain)) => plain,
        Some(Stored::Toasted(stored)) => {
            let copy = cx.alloc_slice(stored)?;
            let value = cx.switch(|| guard(|| unsafe { pg_detoast_datum_packed(copy.as_mut_ptr().cast()) }))?;
            match parse_stored(unsafe {
                varlena_bytes(
                    sift_pg_base::pg::borrow::PgRef::from_raw(value.cast())
                        .ok_or_else(|| SiftError::invariant("missing detoasted value"))?,
                )
            }) {
                Some(Stored::Plain(plain)) => plain,
                _ => return Ok(None),
            }
        }
        None => return Ok(None),
    };
    JsonbContainer::parse(plain).map(Some)
}

/// Adds a row with the stored document. `false` when it is not whole.
fn add_document(cx: McxtRef<'_>, bytes: &[u8], rows: &mut DynBuilder) -> Result<bool, SiftError> {
    let Some(json) = stored_json(cx, bytes)? else { return Ok(false) };
    rows.add_jsonb(Some(&json))?;
    Ok(true)
}

/// The columns of an open granule, decoded into `cx`.
struct DynColumns<'a> {
    view: CGranuleView,
    cx: McxtRef<'a>,
}

impl<'a> DynColumns<'a> {
    /// Values of a column: its elements, or one for each row.
    fn len(&self, col: c_int) -> Result<usize, SiftError> {
        let mut n = 0;
        // SAFETY: the granule is open.
        unsafe { sift_rs_granule_chunk_len(&self.view, col, &mut n)? };
        Ok(n.max(0) as usize)
    }

    /// Runs `decode` on room for every value of the column and its null flag, unless it has none.
    fn values<T: Clone>(
        &self,
        col: c_int,
        empty: T,
        decode: impl FnOnce(&mut [T], &mut [bool]) -> Result<(), SiftError>,
    ) -> Result<Vec<Option<T>>, SiftError> {
        let len = self.len(col)?;
        let (mut values, mut nulls) = (vec![empty; len], vec![false; len]);
        if len > 0 {
            decode(&mut values, &mut nulls)?;
        }
        Ok(values.into_iter().zip(nulls).map(|(value, null)| (!null).then_some(value)).collect())
    }

    fn ints(&self, col: c_int) -> Result<Vec<Option<i64>>, SiftError> {
        // SAFETY: the granule is open and both slices have a place for each value of the column.
        self.values(col, 0, |out, nulls| unsafe { sift_rs_granule_ints(&self.view, col, out, nulls) })
    }

    fn floats(&self, col: c_int) -> Result<Vec<Option<f64>>, SiftError> {
        // SAFETY: as in `ints`.
        self.values(col, 0.0, |out, nulls| unsafe { sift_rs_granule_f8(&self.view, col, out, nulls) })
    }

    fn strings(&self, col: c_int) -> Result<Vec<Option<&'a [u8]>>, SiftError> {
        let len = self.len(col)?;
        let mut cells = vec![CStrCell { p: ptr::null(), len: 0, isnull: true }; len];
        if len > 0 {
            // SAFETY: as in `ints`.
            unsafe { sift_rs_granule_strs_range(&self.view, col, 0, len as c_int, true, &mut cells)? };
        }
        // SAFETY: a cell points into the granule or into `cx`; both live for `'a`.
        let bytes =
            |cell: &CStrCell| (!cell.p.is_null()).then(|| unsafe { opt_slice(cell.p.cast(), cell.len as usize) });
        Ok(cells.iter().map(bytes).collect())
    }

    fn tags(&self, col: c_int) -> Result<Vec<u8>, SiftError> {
        let mut tags = vec![0u8; self.len(col)?];
        if !tags.is_empty() {
            // SAFETY: as in `ints`.
            unsafe { sift_rs_granule_tags(&self.view, col, &mut tags)? };
        }
        Ok(tags)
    }

    /// Reads the bytes kept apart for a value that does not fit its column, empty when there are none.
    fn exception<R>(
        &self,
        col: c_int,
        row: usize,
        read: impl FnOnce(&[u8]) -> Result<R, SiftError>,
    ) -> Result<R, SiftError> {
        let mut reader = CExcReader::default();
        let found = unsafe { sift_rs_granule_exc_payload_in(&self.view, col, row as c_int, &mut reader) };
        let read = found.and_then(|bytes| read(bytes.unwrap_or_default()));
        unsafe { sift_exc_reader_close(&mut reader) };
        read
    }
}

/// The values of the elements of a JSON object, all of one type.
enum ElementValues<'a> {
    Bool(Vec<Option<i64>>),
    Int(Vec<Option<i64>>),
    Float(Vec<Option<f64>>),
    Str(Vec<Option<&'a [u8]>>),
}

impl<'a> ElementValues<'a> {
    fn read(columns: &DynColumns<'a>, probe: &CDynProbe) -> Result<Self, SiftError> {
        Ok(match probe.val_kind as u32 {
            SIFT_CELL_INT if probe.val_is_bool => Self::Bool(columns.ints(probe.val_col)?),
            SIFT_CELL_INT => Self::Int(columns.ints(probe.val_col)?),
            SIFT_CELL_F8 => Self::Float(columns.floats(probe.val_col)?),
            _ => Self::Str(columns.strings(probe.val_col)?),
        })
    }

    /// Puts element `at` under `key`. `false` when it has no value of this type.
    fn put(&self, rows: &mut DynBuilder, key: &[u8], at: usize) -> bool {
        match self {
            Self::Bool(values) => values[at].map(|v| rows.put_bool(key, v != 0)),
            Self::Int(values) => values[at].map(|v| rows.put_i64(key, v)),
            Self::Float(values) => values[at].map(|v| rows.put_f64(key, v)),
            Self::Str(values) => values[at].map(|v| rows.put_str(key, v)),
        }
        .is_some()
    }
}

/// Adds the rows of an index, which stores a document as a list of keys and values.
fn add_index_rows(
    columns: &DynColumns<'_>,
    probe: &CDynProbe,
    nrows: usize,
    rows: &mut DynBuilder,
) -> Result<Option<u64>, SiftError> {
    let len = columns.len(probe.key_col)?;
    if columns.len(probe.val_col)? != len {
        return Ok(None);
    }
    let counts = columns.ints(probe.group_col)?;
    let tags = columns.tags(probe.group_col)?;
    let keys = columns.strings(probe.key_col)?;
    let value_tags = columns.tags(probe.val_col)?;
    let values = ElementValues::read(columns, probe)?;
    let (mut first, mut documents) = (0, 0);
    for row in 0..nrows {
        let Some(count) = counts[row] else {
            if tags[row] != SIFT_COLTAG_OBJECT {
                rows.add_jsonb(None)?;
                continue;
            }
            if !columns.exception(probe.group_col, row, |bytes| add_document(columns.cx, bytes, rows))? {
                return Ok(None);
            }
            documents += 1;
            continue;
        };
        let Some(end) = usize::try_from(count).ok().map(|count| first + count).filter(|&end| end <= len) else {
            return Ok(None);
        };
        rows.begin_row();
        for at in first..end {
            let Some(key) = keys[at] else { return Ok(None) };
            if values.put(rows, key, at) {
                continue;
            }
            match value_tags[at] {
                0 => {}
                SIFT_COLTAG_JNULL => rows.put_null(key),
                _ => {
                    let put = |bytes: &[u8]| {
                        let Some(json) = stored_json(columns.cx, bytes)? else { return Ok(false) };
                        rows.put_jsonb(key, &json)?;
                        Ok(true)
                    };
                    if !columns.exception(probe.val_col, at, put)? {
                        return Ok(None);
                    }
                }
            }
        }
        rows.end_row();
        documents += u64::from(end > first);
        first = end;
    }
    Ok(Some(documents))
}

/// Reads a document that is stored outside its part.
///
/// # Safety
/// `rel` and the store of `probe` are open.
unsafe fn wide_document<'a>(
    rel: &HostRel,
    probe: &CDynProbe,
    cx: McxtRef<'a>,
    reference: &[u8],
) -> Result<&'a [u8], SiftError> {
    let mut request = PartitionTier {
        partition: probe.store.cast(),
        data: reference.as_ptr().cast_mut().cast(),
        source: cx.as_ptr().cast(),
        oid: reference.len() as u32,
        kind: 4,
        mode: 0,
        relation: rel.as_ptr().cast(),
        ..Default::default()
    };
    unsafe {
        request.partition_result()?;
        Ok(varlena_bytes(
            sift_pg_base::pg::borrow::PgRef::from_raw(ptr::with_exposed_provenance(request.value as usize))
                .ok_or_else(|| SiftError::invariant("missing document"))?,
        ))
    }
}

/// Adds the rows of a table, which stores a document as one value.
///
/// # Safety
/// `rel` and the store of `probe` are open.
unsafe fn add_table_rows(
    rel: &HostRel,
    columns: &DynColumns<'_>,
    probe: &CDynProbe,
    nrows: usize,
    rows: &mut DynBuilder,
) -> Result<Option<u64>, SiftError> {
    let cells = columns.strings(probe.jsonb_col)?;
    let tags = columns.tags(probe.jsonb_col)?;
    let mut documents = 0;
    for row in 0..nrows {
        let wide = if tags[row] == SIFT_COLTAG_WIDE_BLOB && probe.has_wide_blob_reader {
            columns.exception(probe.jsonb_col, row, |reference| {
                if reference.is_empty() {
                    return Ok(None);
                }
                let document = unsafe { wide_document(rel, probe, columns.cx, reference)? };
                add_document(columns.cx, document, rows).map(Some)
            })?
        } else {
            None
        };
        let whole = match (wide, cells[row]) {
            (Some(whole), _) => whole,
            (None, None | Some([])) => {
                rows.add_jsonb(None)?;
                continue;
            }
            (None, Some(document)) => add_document(columns.cx, document, rows)?,
        };
        if !whole {
            return Ok(None);
        }
        documents += 1;
    }
    Ok(Some(documents))
}

/// Adds the rows of a granule and returns how many hold a document, or `None` when one cannot be read.
///
/// # Safety
/// `rel` and the store of `probe` are open, `record` has `len` bytes of the granule `desc`, and `dicts` is null or a
/// part with the dictionaries. `cx` is the current context.
pub unsafe fn dyn_add_granule(
    rel: &HostRel,
    probe: &CDynProbe,
    dicts: Option<crate::storage::abi::PartViewRef<'_>>,
    record: &[u8],
    desc: &CGranuleDesc,
    cx: McxtRef<'_>,
    rows: &mut DynBuilder,
) -> Result<Option<u64>, SiftError> {
    let mut columns = DynColumns { view: CGranuleView::new_zeroed(), cx };
    let nrows = usize::from(desc.nrows);
    unsafe {
        if let Some(dicts) = dicts {
            columns.view = sift_rs_granule_open_part(
                sift_pg_col::host::types::PartReader::borrow(rel, dicts.open().raw().as_ptr())?,
                record,
                Some(desc),
            )?;
        } else {
            columns.view = sift_rs_granule_open(record, Some(desc))?;
        }
        if probe.is_index {
            add_index_rows(&columns, probe, nrows, rows)
        } else {
            add_table_rows(rel, &columns, probe, nrows, rows)
        }
    }
}
