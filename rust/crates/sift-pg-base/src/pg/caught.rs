use core::{
    ffi::{CStr, c_char, c_int},
    fmt,
    mem::ManuallyDrop,
    ptr,
};
use sift_abi::{HostMemCtx, PgErrorData, SiftErrBuf, SiftStatus};
use sift_host::{SiftError, SiftErrorKind};

use super::{externs::sift_pg_raise_status, frame::CSiftFfiFrame, mcxt::pg_mcxt_delete};
use crate::kept;

#[repr(C)]
#[derive(Debug, Default)]
pub(super) struct CSiftCaught {
    cx: *mut HostMemCtx,
    data: *mut PgErrorData,
    message: *const c_char,
    detail: *const c_char,
    hint: *const c_char,
    context: *const c_char,
    sqlerrcode: c_int,
    cursorpos: c_int,
    internalpos: c_int,
}

unsafe extern "C-unwind" {
    fn sift_rethrow(caught: *const CSiftCaught) -> !;
    fn sift_status_to_caught(status: SiftStatus, err: *const SiftErrBuf, out: *mut CSiftCaught);
    fn sift_caught_set(caught: *mut CSiftCaught, field: Field, text: *const u8, len: usize);
    fn sift_caught_to_status(caught: *const CSiftCaught, err: *mut SiftErrBuf) -> SiftStatus;
}

/// `SiftErrorField`.
#[repr(C)]
#[derive(Clone, Copy)]
enum Field {
    Detail,
    Hint,
    Context,
}

/// A five-character SQLSTATE in PostgreSQL's packed form.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SqlState(pub c_int);

impl SqlState {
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

/// An error on its way to PostgreSQL: one caught by [`guard`](super::guard()), or one made in Rust.
///
/// A caught error is raised again with every field it had. After an error, PostgreSQL state is only
/// safe to use again once the transaction or a subtransaction has been rolled back, so pass it on.
#[must_use = "a dropped PostgreSQL error leaves the transaction in a failed state"]
pub struct PgError(Box<Source>);

enum Source {
    Caught(Caught),
    Sift(SiftError),
}

struct Caught(CSiftCaught);

impl Drop for Caught {
    fn drop(&mut self) {
        // SAFETY: this value is the only owner of the context that holds the error.
        if !self.0.cx.is_null() {
            unsafe { pg_mcxt_delete(self.0.cx) };
        }
    }
}

impl From<SiftError> for PgError {
    #[cold]
    fn from(error: SiftError) -> Self {
        Self(Box::new(Source::Sift(error)))
    }
}

/// Lets code that still returns [`SiftError`] pass a caught error on. The entry raises it with every
/// field, as long as no other error is raised in between.
impl From<PgError> for SiftError {
    #[cold]
    fn from(error: PgError) -> Self {
        match error.into_source() {
            Source::Caught(caught) => {
                let caught = ManuallyDrop::new(caught);
                let mut buf = SiftErrBuf::zero();
                // SAFETY: C takes over the context and fills the buffer.
                let status = unsafe { sift_caught_to_status(&raw const caught.0, &raw mut buf) };
                Self::from_err_buf(status, &buf)
            }
            Source::Sift(error) => error,
        }
    }
}

/// Fails while this thread keeps the panic of a callback that could not report it. An error of PostgreSQL stays.
#[inline]
pub(super) fn fail_with_kept_panic(result: Result<(), PgError>) -> Result<(), PgError> {
    let status = match &result {
        Ok(()) => SiftStatus::Ok,
        Err(PgError(source)) => match &**source {
            Source::Caught(_) => return result,
            Source::Sift(error) => error.status(),
        },
    };
    if kept::settle(status, None) == status { result } else { Err(kept_panic(status)) }
}

#[cold]
fn kept_panic(status: SiftStatus) -> PgError {
    let mut buf = SiftErrBuf::zero();
    let status = kept::settle(status, Some(&mut buf));
    SiftError::from_err_buf(status, &buf).into()
}

impl PgError {
    fn into_source(self) -> Source {
        *self.0
    }

    /// # Safety
    /// `sift_guard` must have filled `caught`, and nothing else may own its context.
    #[cold]
    pub(super) unsafe fn from_caught(caught: CSiftCaught) -> Self {
        Self(Box::new(Source::Caught(Caught(caught))))
    }

    pub fn new(state: SqlState, message: impl Into<String>) -> Self {
        SiftError::new(SiftErrorKind::HostSqlState {
            sqlstate: state.0 as u32,
            msg: message.into(),
            detail: String::new(),
            hint: String::new(),
        })
        .into()
    }

    /// Replaces the detail.
    #[cold]
    pub fn detail(self, detail: impl AsRef<str>) -> Self {
        self.with(Field::Detail, detail.as_ref())
    }

    /// Replaces the hint.
    #[cold]
    pub fn hint(self, hint: impl AsRef<str>) -> Self {
        self.with(Field::Hint, hint.as_ref())
    }

    /// Adds a line below the context that the error already has.
    #[cold]
    pub fn context(self, context: impl AsRef<str>) -> Self {
        self.with(Field::Context, context.as_ref())
    }

    fn with(mut self, field: Field, text: &str) -> Self {
        if let Source::Sift(error) = &mut *self.0
            && let SiftErrorKind::HostSqlState { detail, hint, .. } = &mut **error
        {
            match field {
                Field::Detail => {
                    text.clone_into(detail);
                    return self;
                }
                Field::Hint => {
                    text.clone_into(hint);
                    return self;
                }
                Field::Context => {}
            }
        }
        let mut caught = self.into_caught();
        // SAFETY: the error is owned here, and C copies the text.
        unsafe { sift_caught_set(&raw mut caught.0, field, text.as_ptr(), text.len()) };
        Self(Box::new(Source::Caught(caught)))
    }

    /// The error as PostgreSQL reports it.
    fn into_caught(self) -> Caught {
        match self.into_source() {
            Source::Caught(caught) => caught,
            Source::Sift(error) => {
                let mut buf = SiftErrBuf::zero();
                error.write_to_buf(&mut buf);
                let mut caught = CSiftCaught::default();
                // SAFETY: C raises the error, catches it and fills `caught`, which then owns it.
                unsafe { sift_status_to_caught(error.status(), &raw const buf, &raw mut caught) };
                Caught(caught)
            }
        }
    }

    pub fn sqlstate(&self) -> SqlState {
        match &*self.0 {
            Source::Caught(caught) => SqlState(caught.0.sqlerrcode),
            Source::Sift(error) => sift_sqlstate(error),
        }
    }

    /// The fields of a caught error, or `None` for an error made in Rust.
    pub fn report(&self) -> Option<PgReport<'_>> {
        match &*self.0 {
            Source::Caught(caught) => Some(PgReport(&caught.0)),
            Source::Sift(_) => None,
        }
    }

    /// Raises the error in PostgreSQL. `frame` names the relation that damage reports refer to.
    ///
    /// # Safety
    /// No frame between here and PostgreSQL may hold a value that needs `Drop`, and `frame` must be
    /// popped and initialized.
    #[cold]
    pub(super) unsafe fn raise(self, frame: *mut CSiftFfiFrame) -> ! {
        match self.into_source() {
            Source::Caught(caught) => {
                let caught = ManuallyDrop::new(caught);
                // SAFETY: C takes over the context, and nothing here needs Drop.
                unsafe { sift_rethrow(&raw const caught.0) }
            }
            Source::Sift(error) => {
                let mut buf = SiftErrBuf::zero();
                error.write_to_buf(&mut buf);
                let status = error.status();
                drop(error);
                // SAFETY: the buffer is plain data that PostgreSQL copies before it jumps.
                unsafe { sift_pg_raise_status(frame.cast(), status, &raw const buf) }
            }
        }
    }
}

impl fmt::Debug for PgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &*self.0 {
            Source::Caught(caught) => fmt::Debug::fmt(&PgReport(&caught.0), f),
            Source::Sift(error) => fmt::Debug::fmt(error, f),
        }
    }
}

/// Borrowed fields of a caught error.
#[derive(Clone, Copy)]
pub struct PgReport<'a>(&'a CSiftCaught);

impl<'a> PgReport<'a> {
    pub fn message(self) -> Option<&'a CStr> {
        self.text(self.0.message)
    }

    pub fn detail(self) -> Option<&'a CStr> {
        self.text(self.0.detail)
    }

    pub fn hint(self) -> Option<&'a CStr> {
        self.text(self.0.hint)
    }

    pub fn context(self) -> Option<&'a CStr> {
        self.text(self.0.context)
    }

    pub fn cursor_position(self) -> i32 {
        self.0.cursorpos
    }

    pub fn internal_position(self) -> i32 {
        self.0.internalpos
    }

    fn text(self, field: *const c_char) -> Option<&'a CStr> {
        // SAFETY: a set field is a C string that lives as long as the borrowed error.
        ptr::NonNull::new(field.cast_mut()).map(|p| unsafe { CStr::from_ptr(p.as_ptr()) })
    }
}

impl fmt::Debug for PgReport<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgReport")
            .field("sqlstate", &format_args!("{}", SqlState(self.0.sqlerrcode)))
            .field("message", &self.message())
            .field("detail", &self.detail())
            .field("hint", &self.hint())
            .field("context", &self.context())
            .finish_non_exhaustive()
    }
}

/// The SQLSTATE that `sift_pg_raise_status` reports for `error`.
fn sift_sqlstate(error: &SiftError) -> SqlState {
    if let SiftErrorKind::HostSqlState { sqlstate, .. } = error.kind() {
        return SqlState(*sqlstate as c_int);
    }
    SqlState::new(match error.status() {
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
