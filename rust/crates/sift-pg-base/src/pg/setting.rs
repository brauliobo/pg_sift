//! Configuration settings, defined from a table of typed rows: see [`pg_settings!`](crate::pg_settings).

use core::ffi::{CStr, c_char, c_int};
use core::ptr;

use sift_pg_sys::pg::{
    DefineCustomBoolVariable, DefineCustomEnumVariable, DefineCustomIntVariable, DefineCustomRealVariable,
    DefineCustomStringVariable, GucBoolAssignHook, GucBoolCheckHook, GucContext, GucEnumAssignHook, GucEnumCheckHook,
    GucIntAssignHook, GucIntCheckHook, GucRealAssignHook, GucRealCheckHook, GucShowHook, GucStringAssignHook,
    GucStringCheckHook, config_enum_entry,
};

use crate::abi::consts::PGC_USERSET;

/// A value of a [`Choice`] setting. The list ends with [`ChoiceValue::END`].
#[repr(transparent)]
#[derive(Copy, Clone, Debug)]
pub struct ChoiceValue(config_enum_entry);
// SAFETY: `name` is null or a `'static` string that nothing writes.
unsafe impl Sync for ChoiceValue {}

impl ChoiceValue {
    pub const END: Self = Self(config_enum_entry { name: ptr::null(), val: 0, hidden: false });
    pub const fn new(name: &'static CStr, val: c_int) -> Self {
        Self(config_enum_entry { name: name.as_ptr(), val, hidden: false })
    }
    /// A spelling that is accepted but not listed.
    pub const fn alias(name: &'static CStr, val: c_int) -> Self {
        Self(config_enum_entry { name: name.as_ptr(), val, hidden: true })
    }
}

/// What a setting holds: the type of its variable, of its default, and the bounds of its values.
pub trait Kind: Sized {
    type Variable;
    type Value: Copy;
    type Bounds: Copy;
    type Check: Copy + Default;
    type Assign: Copy + Default;
    /// # Safety
    /// As [`Setting::define`]; may raise a PostgreSQL error.
    unsafe fn define(setting: &Setting<Self>);
}

#[derive(Debug)]
pub struct Setting<K: Kind> {
    name: &'static CStr,
    short: &'static CStr,
    long: *const c_char,
    variable: *mut K::Variable,
    boot: K::Value,
    bounds: K::Bounds,
    context: c_int,
    flags: c_int,
    check: K::Check,
    assign: K::Assign,
    show: GucShowHook,
}

impl<K: Kind> Setting<K> {
    pub fn new(
        name: &'static CStr,
        short: &'static CStr,
        variable: *mut K::Variable,
        boot: K::Value,
        bounds: K::Bounds,
    ) -> Self {
        let (long, context, flags) = (ptr::null(), PGC_USERSET, 0);
        Self {
            name,
            short,
            long,
            variable,
            boot,
            bounds,
            context,
            flags,
            check: K::Check::default(),
            assign: K::Assign::default(),
            show: None,
        }
    }
    pub fn long(self, text: &'static CStr) -> Self {
        Self { long: text.as_ptr(), ..self }
    }
    /// Who may change it: everyone, unless said otherwise.
    pub fn context(self, context: c_int) -> Self {
        Self { context, ..self }
    }
    pub fn flags(self, flags: c_int) -> Self {
        Self { flags, ..self }
    }
    pub fn check(self, hook: K::Check) -> Self {
        Self { check: hook, ..self }
    }
    pub fn assign(self, hook: K::Assign) -> Self {
        Self { assign: hook, ..self }
    }
    pub fn show(self, hook: GucShowHook) -> Self {
        Self { show: hook, ..self }
    }
    /// # Safety
    /// Call from `_PG_init` with no value live that has a destructor: an error leaves through these frames. The variable must stay valid and be written by PostgreSQL alone.
    pub unsafe fn define(self) {
        // SAFETY: PostgreSQL catches an error of `_PG_init`; the caller vouches for the rest.
        unsafe { K::define(&self) }
    }
}

macro_rules! kind {
    ($kind:ident($variable:ty, $value:ty, $bounds:ty, $check:ty, $assign:ty), $define:ident, |$b:ident| $($bound:expr),*) => {
        #[derive(Debug)]
        pub enum $kind {}
        impl Kind for $kind {
            type Variable = $variable;
            type Value = $value;
            type Bounds = $bounds;
            type Check = $check;
            type Assign = $assign;
            unsafe fn define(s: &Setting<Self>) {
                let $b = s.bounds;
                // SAFETY: the texts are `'static`, the caller vouches for the variable, and the hooks have the types PostgreSQL calls.
                unsafe {
                    $define(s.name.as_ptr(), s.short.as_ptr(), s.long, s.variable, s.boot, $($bound,)* GucContext(s.context as u32), s.flags, s.check, s.assign, s.show)
                }
            }
        }
    };
}
kind!(Bool(bool, bool, (), GucBoolCheckHook, GucBoolAssignHook), DefineCustomBoolVariable, |_b|);
kind!(Int(c_int, c_int, (c_int, c_int), GucIntCheckHook, GucIntAssignHook), DefineCustomIntVariable, |b| b.0, b.1);
kind!(Real(f64, f64, (f64, f64), GucRealCheckHook, GucRealAssignHook), DefineCustomRealVariable, |b| b.0, b.1);
kind!(Text(*mut c_char, *const c_char, (), GucStringCheckHook, GucStringAssignHook), DefineCustomStringVariable, |_b|);
kind!(
    Choice(c_int, c_int, &'static [ChoiceValue], GucEnumCheckHook, GucEnumAssignHook),
    DefineCustomEnumVariable,
    |b| b.as_ptr().cast()
);

/// Defines settings: `Kind(name, text, variable, default, bounds..).option(value);`. Use it under the contract of [`Setting::define`](crate::pg::setting::Setting::define).
#[macro_export]
macro_rules! pg_settings {
    ($($(#[$cfg:meta])* $kind:ident($name:expr, $short:expr, $variable:expr, $boot:expr $(, $bound:expr)*) $(.$option:ident($value:expr))*;)*) => {
        $($(#[$cfg])* $crate::pg::setting::Setting::<$kind>::new($name, $short, $variable, $boot, ($($bound),*))$(.$option($value))*.define();)*
    };
}
