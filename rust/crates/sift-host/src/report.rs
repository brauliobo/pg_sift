//! PostgreSQL errors as Rust keeps them, apart from the memory of PostgreSQL.

use core::{ffi::c_int, fmt};
use std::{borrow::Cow, ffi::CString};

use sift_abi::SiftStatus;

use crate::{SiftError, SiftErrorKind};

/// A five-character SQLSTATE in PostgreSQL's packed form.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SqlState(pub c_int);

impl SqlState {
    pub const FEATURE_NOT_SUPPORTED: Self = Self::new(b"0A000");

    pub const fn new(code: &[u8; 5]) -> Self {
        const fn six(byte: u8) -> c_int {
            (byte.wrapping_sub(b'0') & 0x3f) as c_int
        }
        let [a, b, c, d, e] = *code;
        Self(six(a) | six(b) << 6 | six(c) << 12 | six(d) << 18 | six(e) << 24)
    }
}

impl fmt::Display for SqlState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (0..5).try_for_each(|i| write!(f, "{}", char::from((((self.0 >> (6 * i)) & 0x3f) as u8) + b'0')))
    }
}

/// The fields of `ErrorData`. A text is in the encoding of the database.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HostReport {
    pub output_to_server: bool,
    pub output_to_client: bool,
    pub hide_stmt: bool,
    pub hide_ctx: bool,
    pub filename: Option<CString>,
    pub lineno: c_int,
    pub funcname: Option<CString>,
    pub domain: Option<CString>,
    pub context_domain: Option<CString>,
    pub sqlerrcode: c_int,
    pub message: Option<CString>,
    pub detail: Option<CString>,
    pub detail_log: Option<CString>,
    pub hint: Option<CString>,
    pub context: Option<CString>,
    pub backtrace: Option<CString>,
    pub message_id: Option<CString>,
    pub schema_name: Option<CString>,
    pub table_name: Option<CString>,
    pub column_name: Option<CString>,
    pub datatype_name: Option<CString>,
    pub constraint_name: Option<CString>,
    pub cursorpos: c_int,
    pub internalpos: c_int,
    pub internalquery: Option<CString>,
    pub saved_errno: c_int,
}

fn text(bytes: impl Into<Vec<u8>>) -> Option<CString> {
    let mut bytes = bytes.into();
    bytes.retain(|&byte| byte != 0);
    CString::new(bytes).ok()
}

impl HostReport {
    pub fn set_detail(&mut self, detail: &str) {
        self.detail = text(detail);
    }

    pub fn set_hint(&mut self, hint: &str) {
        self.hint = text(hint);
    }

    /// Adds a line below the context that the error already has.
    pub fn add_context(&mut self, line: &str) {
        let above = self.context.take().map(|above| [above.as_bytes(), b"\n"].concat()).unwrap_or_default();
        self.context = text([&above, line.as_bytes()].concat());
    }

    /// Adds a line above the context that the error already has, for a place inside those that it names.
    pub fn add_inner_context(&mut self, line: &str) {
        let below = self.context.take().map(|below| [b"\n", below.as_bytes()].concat()).unwrap_or_default();
        self.context = text([line.as_bytes(), &below].concat());
    }
}

impl SiftError {
    /// Every field of the PostgreSQL error that this is, or `None` for an error made in Rust.
    pub fn report(&self) -> Option<&HostReport> {
        self.0.report.as_deref()
    }

    #[cold]
    pub fn with_report(mut self, report: HostReport) -> Self {
        self.0.report = Some(Box::new(report));
        self
    }

    pub fn into_report(self) -> Option<HostReport> {
        self.0.report.map(|report| *report)
    }

    fn reported(&self, text: fn(&HostReport) -> &Option<CString>) -> Option<Cow<'_, str>> {
        self.report().and_then(|report| text(report).as_ref()).map(|text| text.to_string_lossy())
    }

    /// The message as PostgreSQL reports it.
    pub fn reported_message(&self) -> Cow<'_, str> {
        self.reported(|report| &report.message).unwrap_or_else(|| self.to_string().into())
    }

    /// The detail as PostgreSQL reports it, or an empty text.
    pub fn reported_detail(&self) -> Cow<'_, str> {
        self.reported(|report| &report.detail).unwrap_or_else(|| self.detail().into())
    }

    /// The message and the detail in one line, for a report that quotes this error.
    pub fn summary(&self) -> String {
        let (message, detail) = (self.reported_message(), self.reported_detail());
        if detail.is_empty() { message.into() } else { format!("{message}: {detail}") }
    }

    /// The SQLSTATE that PostgreSQL reports for this error.
    pub fn sqlstate(&self) -> SqlState {
        if let Some(report) = self.report() {
            return SqlState(report.sqlerrcode);
        }
        if let SiftErrorKind::HostSqlState { sqlstate, .. } = self.kind() {
            return SqlState(*sqlstate as c_int);
        }
        SqlState::new(match self.status() {
            SiftStatus::ErrCorruptIndex | SiftStatus::ErrCorruptOtherIndex => b"XX002",
            SiftStatus::ErrCorruptData | SiftStatus::ErrCorruptOtherData => b"XX001",
            SiftStatus::ErrLimit | SiftStatus::ErrArenaFull | SiftStatus::ErrWorkMem => b"54000",
            SiftStatus::ErrUnsupported => b"0A000",
            SiftStatus::ErrPrereq => b"55000",
            SiftStatus::ErrInvalidParam => b"22023",
            SiftStatus::ErrRange => b"22003",
            SiftStatus::ErrSyntax => b"42601",
            SiftStatus::ErrRegex => b"2201B",
            SiftStatus::ErrEncoding => b"22021",
            SiftStatus::ErrSerialization => b"40001",
            SiftStatus::ErrOom => b"53200",
            SiftStatus::ErrCanceled => b"57014",
            _ => b"XX000",
        })
    }
}
