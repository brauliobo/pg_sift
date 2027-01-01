/// A library that the dynamic loader has opened.
pub enum LoadedLibrary {}

/// Room for the `sigset_t` of every system.
#[repr(C, align(8))]
pub struct SignalSet(pub [u8; 128]);

unsafe extern "C" {
    pub fn dlopen(
        name: *const ::core::ffi::c_char,
        flags: ::core::ffi::c_int,
    ) -> Option<::core::ptr::NonNull<LoadedLibrary>>;
    /// Declared for the one function that is looked up this way.
    pub fn dlsym(
        library: ::core::ptr::NonNull<LoadedLibrary>,
        name: *const ::core::ffi::c_char,
    ) -> PFN_vkGetInstanceProcAddr;
    pub fn dlclose(library: ::core::ptr::NonNull<LoadedLibrary>) -> ::core::ffi::c_int;
    pub fn dlerror() -> *const ::core::ffi::c_char;
    pub fn sigfillset(set: &mut SignalSet) -> ::core::ffi::c_int;
    pub fn pthread_sigmask(how: ::core::ffi::c_int, set: &SignalSet, old: Option<&mut SignalSet>)
    -> ::core::ffi::c_int;
}
