use sift_pg_base::pg::SqlState;

pub(crate) const FEATURE_NOT_SUPPORTED: SqlState = SqlState::new(b"0A000");
pub(crate) const INTERNAL_ERROR: SqlState = SqlState::new(b"XX000");
pub(crate) const INVALID_PARAMETER_VALUE: SqlState = SqlState::new(b"22023");
pub(crate) const OBJECT_NOT_IN_PREREQUISITE_STATE: SqlState = SqlState::new(b"55000");
pub(crate) const PROGRAM_LIMIT_EXCEEDED: SqlState = SqlState::new(b"54000");
pub(crate) const UNDEFINED_FUNCTION: SqlState = SqlState::new(b"42883");
pub(crate) const WRONG_OBJECT_TYPE: SqlState = SqlState::new(b"42809");
