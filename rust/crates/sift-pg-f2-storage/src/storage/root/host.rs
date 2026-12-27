use sift_host::SiftError;

pub(crate) fn pg_sqlstate_err(code: [u8; 5], msg: String, hint: &str) -> SiftError {
    SiftError::HostSqlState {
        sqlstate: sift_col_am::am_orch::make_sqlstate(code[0], code[1], code[2], code[3], code[4])
            as u32,
        msg,
        detail: String::new(),
        hint: hint.to_owned(),
    }
}
