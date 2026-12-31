//! The error for two rows with the same key.

use crate::f2::storage::l0::uniq::key::UniqueKeyValues;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_OID;
use sift_host::SiftError;
use sift_pg_base::cstr::cstr_bytes;
use sift_pg_base::pg::{PgError, RelFields as _, SqlState, guard};
use sift_pg_sys::pg;

const UNIQUE_VIOLATION: SqlState = SqlState::new(b"23505");

/// Whether the user can see the rows of the table.
fn is_readable(table: &HostRel) -> Result<bool, PgError> {
    let table = table.oid();
    // SAFETY: both functions take the number of any table.
    guard(|| unsafe {
        pg::pg_class_aclcheck(table, pg::GetUserId(), pg::ACL_SELECT as pg::AclMode) == pg::AclResult::ACLCHECK_OK
            && pg::check_enable_rls(table, INVALID_OID, true) != pg::RLS_ENABLED
    })
}

/// The key as `(columns)=(values)`, in the encoding of the database.
fn text(index: &HostRel, key: &UniqueKeyValues<'_>) -> Result<Vec<u8>, PgError> {
    let (mut names, mut values) = (Vec::new(), Vec::new());
    for (at, (&value, &null)) in key.values().iter().zip(key.nulls()).enumerate() {
        let Some(column) = index.column(at) else {
            return Err(SiftError::invariant("a key has too many columns").into());
        };
        names.push(column.name().to_vec());
        if null {
            values.push(b"null".to_vec());
            continue;
        }
        // SAFETY: the value is of the type of its column. The text ends with a zero byte and is copied.
        values.push(unsafe {
            cstr_bytes(guard(|| {
                let (mut output, mut varlena) = (INVALID_OID, false);
                pg::getTypeOutputInfo(column.type_id, &raw mut output, &raw mut varlena);
                pg::OidOutputFunctionCall(output, value)
            })?)
            .to_vec()
        });
    }
    Ok([b"(", &names.join(&b", "[..])[..], b")=(", &values.join(&b", "[..]), b")"].concat())
}

/// The error for a second row with the key: one that is added, or found while the index is built.
pub(super) fn violation(index: &HostRel, table: &HostRel, key: &UniqueKeyValues<'_>, building: bool) -> SiftError {
    let name = index.name();
    let (message, end) = if building {
        (format!("could not create unique index \"{name}\""), " is duplicated.")
    } else {
        (format!("duplicate key value violates unique constraint \"{name}\""), " already exists.")
    };
    let error = PgError::new(UNIQUE_VIOLATION, message);
    let detail = is_readable(table).and_then(|shown| shown.then(|| text(index, key)).transpose());
    match detail {
        Ok(detail) => {
            let detail = detail.map(|key| [b"Key ", &key[..], end.as_bytes()].concat());
            error.of_constraint(table, &name, detail).into()
        }
        Err(failed) => failed.into(),
    }
}
