//! The output of `EXPLAIN` for one node.

use core::{ffi::CStr, ptr};
use std::ffi::CString;

use sift_abi::PgExplainState;
use sift_host::SiftError;
use sift_pg_sys::pg::{self, ExplainState, List};

use super::{PgError, guard};

#[derive(Clone, Copy, Debug)]
pub enum Property<'a> {
    Text(&'a CStr),
    Integer(i64),
    Unsigned(u64),
    /// A number and how many digits it shows after the point.
    Float(f64, i32),
    Boolean(bool),
    List(&'a [&'a CStr]),
    /// A list inside of a group that has no labels.
    NestedList(&'a [&'a CStr]),
}

pub trait Explain {
    fn analyze(&self) -> bool;
    fn verbose(&self) -> bool;
    /// Whether the output is text for people, not JSON, XML or YAML.
    fn is_text(&self) -> bool;
    /// Shows `value`, with the unit of a number.
    fn measure(&self, label: &CStr, unit: Option<&CStr>, value: Property<'_>) -> Result<(), PgError>;
    /// Opens a group of properties, which the text format does not show. The group has a name in its parent
    /// when it has a `label`, and its properties have names when they are `labeled`.
    fn open_group(&self, kind: &CStr, label: Option<&CStr>, labeled: bool) -> Result<(), PgError>;
    /// Closes the group that `open_group` opened with the same values.
    fn close_group(&self, kind: &CStr, label: Option<&CStr>, labeled: bool) -> Result<(), PgError>;

    fn text(&self, label: &CStr, value: &CStr) -> Result<(), PgError> {
        self.measure(label, None, Property::Text(value))
    }

    /// Shows a text that was made for this output.
    fn words(&self, label: &CStr, value: &str) -> Result<(), PgError> {
        self.text(label, &CString::new(value).map_err(|_| SiftError::invariant("an EXPLAIN text has a null byte"))?)
    }

    fn integer(&self, label: &CStr, value: i64) -> Result<(), PgError> {
        self.measure(label, None, Property::Integer(value))
    }

    fn unsigned(&self, label: &CStr, value: u64) -> Result<(), PgError> {
        self.measure(label, None, Property::Unsigned(value))
    }

    fn float(&self, label: &CStr, value: f64, digits: i32) -> Result<(), PgError> {
        self.measure(label, None, Property::Float(value, digits))
    }

    fn boolean(&self, label: &CStr, value: bool) -> Result<(), PgError> {
        self.measure(label, None, Property::Boolean(value))
    }

    fn list(&self, label: &CStr, items: &[impl AsRef<CStr>]) -> Result<(), PgError> {
        self.measure(label, None, Property::List(&items.iter().map(AsRef::as_ref).collect::<Vec<_>>()))
    }
}

struct Options {
    analyze: bool,
    verbose: bool,
    is_text: bool,
}

#[inline]
fn options(out: &PgExplainState) -> Options {
    let out = out.as_ptr().cast::<ExplainState>();
    // SAFETY: PostgreSQL passed a live state.
    let (analyze, verbose, format) = unsafe { ((*out).analyze, (*out).verbose, (*out).format) };
    Options { analyze, verbose, is_text: format == pg::ExplainFormat::EXPLAIN_FORMAT_TEXT }
}

/// A list of the texts for the time of one call.
///
/// # Safety
/// It must run in a guard.
unsafe fn texts(items: &[&CStr]) -> *mut List {
    // SAFETY: the caller has a guard, and the list is made here.
    items.iter().fold(ptr::null_mut(), |list, item| unsafe { pg::lappend(list, item.as_ptr().cast_mut().cast()) })
}

impl Explain for PgExplainState {
    #[inline]
    fn analyze(&self) -> bool {
        options(self).analyze
    }

    #[inline]
    fn verbose(&self) -> bool {
        options(self).verbose
    }

    #[inline]
    fn is_text(&self) -> bool {
        options(self).is_text
    }

    fn measure(&self, label: &CStr, unit: Option<&CStr>, value: Property<'_>) -> Result<(), PgError> {
        let (out, label) = (self.as_ptr().cast(), label.as_ptr());
        let unit = unit.map_or(ptr::null(), CStr::as_ptr);
        // SAFETY: the state is live, and the texts live for the call.
        guard(|| unsafe {
            match value {
                Property::Text(text) => pg::ExplainPropertyText(label, text.as_ptr(), out),
                Property::Integer(number) => pg::ExplainPropertyInteger(label, unit, number, out),
                Property::Unsigned(number) => pg::ExplainPropertyUInteger(label, unit, number, out),
                Property::Float(number, digits) => pg::ExplainPropertyFloat(label, unit, number, digits, out),
                Property::Boolean(flag) => pg::ExplainPropertyBool(label, flag, out),
                Property::List(items) => pg::ExplainPropertyList(label, texts(items), out),
                Property::NestedList(items) => pg::ExplainPropertyListNested(label, texts(items), out),
            }
        })
    }

    fn open_group(&self, kind: &CStr, label: Option<&CStr>, labeled: bool) -> Result<(), PgError> {
        let label = label.map_or(ptr::null(), CStr::as_ptr);
        // SAFETY: the state is live.
        guard(|| unsafe { pg::ExplainOpenGroup(kind.as_ptr(), label, labeled, self.as_ptr().cast()) })
    }

    fn close_group(&self, kind: &CStr, label: Option<&CStr>, labeled: bool) -> Result<(), PgError> {
        let label = label.map_or(ptr::null(), CStr::as_ptr);
        // SAFETY: the state is live.
        guard(|| unsafe { pg::ExplainCloseGroup(kind.as_ptr(), label, labeled, self.as_ptr().cast()) })
    }
}

/// How a line shows one of its numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Show {
    /// Also when it is zero.
    Always,
    /// In parentheses, as a part of the number before it.
    Detail,
    /// The text format leaves a zero out, unless the statement asks for `VERBOSE`.
    NonZeroText,
    /// Every format leaves a zero out.
    NonZero,
}

/// Numbers that the text format shows together in one line and the other formats as one property each.
#[derive(Debug)]
pub struct ExplainLine<'a> {
    out: &'a PgExplainState,
    label: &'a CStr,
    text: String,
    open: bool,
}

impl<'a> ExplainLine<'a> {
    pub const fn new(out: &'a PgExplainState, label: &'a CStr) -> Self {
        Self { out, label, text: String::new(), open: false }
    }

    pub fn integer(&mut self, label: &CStr, words: &str, value: i64, show: Show) -> Result<(), PgError> {
        if !self.out.is_text() {
            return if value == 0 && show == Show::NonZero { Ok(()) } else { self.out.integer(label, value) };
        }
        if value != 0 || matches!(show, Show::Always | Show::Detail) || self.out.verbose() {
            self.add(&value.to_string(), words, show == Show::Detail);
        }
        Ok(())
    }

    pub fn percent(&mut self, label: &CStr, words: &str, value: f64) -> Result<(), PgError> {
        if !self.out.is_text() {
            return self.out.measure(label, Some(c"%"), Property::Float(value, 1));
        }
        self.add(&format!("{value:.1}%"), words, false);
        Ok(())
    }

    fn add(&mut self, number: &str, words: &str, detail: bool) {
        let detail = detail && !self.text.is_empty();
        let before = match (self.text.is_empty(), self.open, detail) {
            (true, ..) => "",
            (_, true, true) | (_, false, false) => ", ",
            (_, false, true) => " (",
            (_, true, false) => "), ",
        };
        self.text.extend([before, number, " ", words]);
        self.open = detail;
    }

    pub fn show(mut self) -> Result<(), PgError> {
        if self.open {
            self.text.push(')');
        }
        if self.text.is_empty() { Ok(()) } else { self.out.words(self.label, &self.text) }
    }
}
