//! macOS system memory-pressure notifications through libdispatch.
//!
//! A private serial dispatch queue owns one `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE` source.
//! The source subscribes to normal, warning and critical transitions and invokes a user handler
//! with the event mask, so callers can also observe recovery to normal memory pressure. The
//! handler runs on the dispatch queue; callers must make it thread-safe.
//! Dropping the monitor cancels the source, drains the queue, releases the dispatch objects
//! and then frees the handler context. No global state is kept.

use std::ffi::{c_char, c_void};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;

/// The system memory pressure condition has returned to normal.
pub const DISPATCH_MEMORYPRESSURE_NORMAL: usize = 0x01;
/// The system memory pressure condition is at the warning stage.
pub const DISPATCH_MEMORYPRESSURE_WARN: usize = 0x02;
/// The system memory pressure condition is at the critical stage.
pub const DISPATCH_MEMORYPRESSURE_CRITICAL: usize = 0x04;

const PRESSURE_MASK: usize = DISPATCH_MEMORYPRESSURE_WARN | DISPATCH_MEMORYPRESSURE_CRITICAL;
const SUBSCRIBED_MASK: usize = DISPATCH_MEMORYPRESSURE_NORMAL | PRESSURE_MASK;

/// Event mask delivered by a [`MemoryPressureMonitor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryPressureEvent(usize);

impl MemoryPressureEvent {
    pub const NORMAL: Self = Self(DISPATCH_MEMORYPRESSURE_NORMAL);
    pub const WARN: Self = Self(DISPATCH_MEMORYPRESSURE_WARN);
    pub const CRITICAL: Self = Self(DISPATCH_MEMORYPRESSURE_CRITICAL);

    /// Build an event from the raw libdispatch mask.
    pub const fn from_mask(mask: usize) -> Self {
        Self(mask)
    }

    /// The raw libdispatch mask.
    pub const fn mask(self) -> usize {
        self.0
    }

    /// True when the mask contains a warning or critical pressure event.
    pub const fn is_pressure(self) -> bool {
        self.0 & PRESSURE_MASK != 0
    }

    /// True when the mask reports normal pressure without a warning or critical flag.
    pub const fn is_normal(self) -> bool {
        self.0 & DISPATCH_MEMORYPRESSURE_NORMAL != 0 && self.0 & PRESSURE_MASK == 0
    }
}

type DispatchObject = *mut c_void;

/// Opaque libdispatch source type. `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE` is the address of the
/// exported `_dispatch_source_type_memorypressure` object.
#[repr(C)]
struct DispatchSourceType {
    _private: [u8; 0],
}

extern "C" {
    static _dispatch_source_type_memorypressure: DispatchSourceType;
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> DispatchObject;
    fn dispatch_source_create(
        kind: *const DispatchSourceType,
        handle: usize,
        mask: usize,
        queue: DispatchObject,
    ) -> DispatchObject;
    fn dispatch_set_context(object: DispatchObject, context: *mut c_void);
    fn dispatch_source_set_event_handler_f(
        source: DispatchObject,
        handler: Option<unsafe extern "C" fn(*mut c_void)>,
    );
    fn dispatch_source_get_data(source: DispatchObject) -> usize;
    fn dispatch_resume(object: DispatchObject);
    fn dispatch_source_cancel(source: DispatchObject);
    fn dispatch_sync_f(
        queue: DispatchObject,
        context: *mut c_void,
        work: Option<unsafe extern "C" fn(*mut c_void)>,
    );
    fn dispatch_release(object: DispatchObject);
}

struct MonitorContext {
    source: DispatchObject,
    handler: Box<dyn Fn(MemoryPressureEvent) + Send>,
}

unsafe extern "C" fn event_handler(context: *mut c_void) {
    if context.is_null() {
        return;
    }
    // SAFETY: the context stays alive until the source is cancelled and the private queue is
    // drained in `MemoryPressureMonitor::drop`.
    let context = &*context.cast::<MonitorContext>();
    let source = context.source;
    if source.is_null() {
        return;
    }
    // SAFETY: `source` is a valid live dispatch source for the duration of the handler.
    let event = MemoryPressureEvent::from_mask(unsafe { dispatch_source_get_data(source) });
    let _ = catch_unwind(AssertUnwindSafe(|| (context.handler)(event)));
}

unsafe extern "C" fn drain_queue(_: *mut c_void) {}

/// A live macOS memory-pressure dispatch source.
pub struct MemoryPressureMonitor {
    source: DispatchObject,
    queue: DispatchObject,
    context: *mut MonitorContext,
}

// SAFETY: the monitor owns the dispatch objects and context exclusively; the handler is `Send`
// and the source is only cancelled or released from the owning thread.
unsafe impl Send for MemoryPressureMonitor {}

impl MemoryPressureMonitor {
    /// Starts a memory-pressure monitor on a private serial queue. The handler runs for normal,
    /// warning and critical transitions until the returned monitor is dropped.
    // `c"..."` literals need Rust 1.77; the workspace MSRV is 1.75.
    #[allow(clippy::manual_c_str_literals)]
    pub fn start(handler: impl Fn(MemoryPressureEvent) + Send + 'static) -> Result<Self, String> {
        // SAFETY: the label is a NUL-terminated C string and `attr` is null for a serial queue.
        let queue = unsafe {
            dispatch_queue_create(
                b"com.elvora.arcane.memory-pressure\0"
                    .as_ptr()
                    .cast::<c_char>(),
                ptr::null(),
            )
        };
        if queue.is_null() {
            return Err("macOS could not create a memory-pressure dispatch queue".to_owned());
        }
        // SAFETY: the source type is the exported memory-pressure type, the handle is unused
        // (zero), the mask requests normal, warning and critical events, and the queue is live.
        let source = unsafe {
            dispatch_source_create(
                &_dispatch_source_type_memorypressure,
                0,
                SUBSCRIBED_MASK,
                queue,
            )
        };
        if source.is_null() {
            // SAFETY: the queue was created above and has no other owner.
            unsafe { dispatch_release(queue) };
            return Err("macOS could not create a memory-pressure dispatch source".to_owned());
        }
        let context = Box::into_raw(Box::new(MonitorContext {
            source,
            handler: Box::new(handler),
        }));
        // SAFETY: the context is a heap allocation that stays alive until `Drop`, and the
        // source is suspended until `dispatch_resume`.
        unsafe {
            dispatch_set_context(source, context.cast());
            dispatch_source_set_event_handler_f(source, Some(event_handler));
            dispatch_resume(source);
        }
        Ok(Self {
            source,
            queue,
            context,
        })
    }

    /// Invoke the installed handler directly, without a system event. Tests use this to verify
    /// the callback their owner registered with [`Self::start`].
    #[doc(hidden)]
    pub fn deliver_for_test(&self, event: MemoryPressureEvent) {
        // SAFETY: `self.context` stays valid for the lifetime of the monitor and the handler
        // contract requires thread-safety.
        let context = unsafe { &*self.context };
        (context.handler)(event);
    }
}

impl Drop for MemoryPressureMonitor {
    fn drop(&mut self) {
        // SAFETY: cancel prevents future handler calls; the synchronous no-op drains any
        // handler already running or queued on the private serial queue before the context is
        // freed. The source and queue are then released and the context is reclaimed once.
        unsafe {
            dispatch_source_cancel(self.source);
            dispatch_sync_f(self.queue, ptr::null_mut(), Some(drain_queue));
            dispatch_release(self.source);
            dispatch_release(self.queue);
            drop(Box::from_raw(self.context));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_masks_report_pressure_only_for_warn_or_critical() {
        assert!(!MemoryPressureEvent::NORMAL.is_pressure());
        assert!(MemoryPressureEvent::WARN.is_pressure());
        assert!(MemoryPressureEvent::CRITICAL.is_pressure());
        assert!(MemoryPressureEvent::NORMAL.is_normal());
        assert!(!MemoryPressureEvent::WARN.is_normal());
        assert!(!MemoryPressureEvent::CRITICAL.is_normal());
        assert!(!MemoryPressureEvent::from_mask(0).is_normal());
        assert!(!MemoryPressureEvent::from_mask(0x80).is_normal());
        let combined = MemoryPressureEvent::from_mask(
            DISPATCH_MEMORYPRESSURE_NORMAL | DISPATCH_MEMORYPRESSURE_WARN,
        );
        assert_eq!(
            combined.mask(),
            DISPATCH_MEMORYPRESSURE_NORMAL | DISPATCH_MEMORYPRESSURE_WARN
        );
        assert!(combined.is_pressure());
        assert!(!combined.is_normal());
        assert!(!MemoryPressureEvent::from_mask(0).is_pressure());
        assert!(!MemoryPressureEvent::from_mask(0x80).is_pressure());
    }

    #[test]
    fn monitor_starts_a_real_dispatch_source_and_stops_cleanly() {
        let monitor =
            MemoryPressureMonitor::start(|_event| {}).expect("memory-pressure dispatch source");
        drop(monitor);
    }

    #[test]
    fn a_test_event_reaches_the_registered_handler() {
        use std::sync::mpsc;
        use std::time::Duration;

        let (sender, receiver) = mpsc::channel();
        let monitor = MemoryPressureMonitor::start(move |event| {
            let _ = sender.send(event);
        })
        .expect("memory-pressure dispatch source");
        monitor.deliver_for_test(MemoryPressureEvent::WARN);
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(1)),
            Ok(MemoryPressureEvent::WARN)
        );
    }
}
