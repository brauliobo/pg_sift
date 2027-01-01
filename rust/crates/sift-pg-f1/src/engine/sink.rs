use crate::engine::cube_orch::CubeState;
use crate::engine::stored::UnitReader;
use core::ptr;
use sift_abi::handles::SiftF1UnitSink;
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;

/// Answers units of rows from what is stored about them.
pub(crate) trait UnitSink {
    /// True when the sink answered the unit, so its rows are not read.
    fn unit(&mut self, unit: &UnitReader<'_>) -> Result<bool, SiftError>;
    fn cube(&mut self) -> Option<&mut CubeState> {
        None
    }
}

pub(crate) type SinkRef<'a> = &'a mut (dyn UnitSink + 'a);

/// A sink behind the handle that C code stores.
pub(crate) struct HeldSink<'a>(Box<dyn UnitSink + 'a>);

impl<'a> HeldSink<'a> {
    pub(crate) fn new(sink: impl UnitSink + 'a) -> Self {
        Self(Box::new(sink))
    }
    pub(crate) fn handle(&mut self) -> &mut SiftF1UnitSink {
        // SAFETY: the handle type has no size, and only `from_handle` reads behind it.
        unsafe { &mut *ptr::from_mut(self).cast() }
    }
}

/// A sink that lives as long as `cx`.
pub(crate) fn hold<'a>(cx: McxtRef<'a>, sink: impl UnitSink + 'a) -> Result<&'a mut SiftF1UnitSink, SiftError> {
    // SAFETY: the context owns the sink and drops it when it is reset.
    unsafe {
        let (held, _) = crate::pg::mcxt::pg_own_box(cx.as_ptr().cast(), HeldSink::new(sink))?;
        Ok((*held).handle())
    }
}

/// # Safety
/// `handle` came from [`HeldSink::handle`] or [`hold`], and its sink is used by nobody else during `'a`.
pub(crate) unsafe fn from_handle<'a>(handle: &'a mut SiftF1UnitSink) -> SinkRef<'a> {
    unsafe { &mut *(*ptr::from_mut(handle).cast::<HeldSink<'a>>()).0 }
}

/// Offers a unit to a sink, if there is one.
pub(crate) fn offer(sink: Option<&mut (dyn UnitSink + '_)>, unit: &UnitReader<'_>) -> Result<bool, SiftError> {
    let Some(sink) = sink else { return Ok(false) };
    // SAFETY: a PostgreSQL error raised inside the sink stops here. The sinks keep what they own in memory contexts
    // or in `self`, which outlives this frame.
    unsafe { sift_pg_base::pg::pg_try_call(|| sink.unit(unit)) }?
}
