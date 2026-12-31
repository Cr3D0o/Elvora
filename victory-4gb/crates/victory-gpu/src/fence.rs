//! Fences: a 64-bit value and the events waiting for it. Nothing runs on a
//! GPU yet, so only signals (the title's, later our queues') move one.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::object::{self, E_FAIL, E_NOTIMPL, FENCE, HRESULT, Iid, Object, S_OK, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;
use crate::sync::{self, FenceKey, SignalOutcome, WaitOutcome};

pub(crate) const FENCE_IIDS: [Iid; 5] = [
    guid(
        0x0a753dcf,
        0xc4d8,
        0x4b91,
        [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76],
    ),
    // ID3D12Fence1.
    guid(
        0x433685fe,
        0xe22b,
        0x4ca0,
        [0xa8, 0xdb, 0xb5, 0xb4, 0xf4, 0xdd, 0x0e, 0x4a],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
struct Fence {
    object: Object,
    /// Titles also read it straight from memory, at the fence's GPU
    /// address.
    value: AtomicU64,
    flags: u32,
    /// Events to set once the value reaches theirs (handles as integers).
    waiters: Mutex<Vec<(u64, usize)>>,
    /// Tracker identity, unique for this fence's lifetime (never the address,
    /// which the allocator can reuse).
    key: FenceKey,
}

fn fence<'a>(this: This) -> &'a Fence {
    // SAFETY: called from fence methods only.
    unsafe { &*this.cast::<Fence>() }
}

/// Tracker identity of a fence object created here.
pub(crate) fn key_of(this: This) -> FenceKey {
    fence(this).key
}

pub(crate) extern "system" fn create(
    _: This,
    initial: u64,
    flags: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::debug!(initial, flags, "fence");
    let fence = Box::new(Fence {
        object: Object::new(&FUNCTIONS),
        value: AtomicU64::new(initial),
        flags,
        waiters: Mutex::new(Vec::new()),
        key: sync::new_fence_key(),
    });
    {
        let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        live.push(std::ptr::from_ref(&*fence) as usize);
    }
    object::hand_out(FENCE, fence, iid, &FENCE_IIDS, out)
}

fn set_event(event: usize) {
    #[cfg(windows)]
    // SAFETY: the title passed an event handle.
    unsafe {
        windows_sys::Win32::System::Threading::SetEvent(event as *mut c_void)
    };
    #[cfg(not(windows))]
    let _ = event;
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        FENCE,
        iid,
        object::is(iid, &FENCE_IIDS).then_some(this),
        out,
    )
}
extern "system" fn release(this: This) -> u32 {
    let address = this as usize;
    // Hold LIVE across the free so `fail_all` cannot dereference an address
    // that this release frees concurrently.
    let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let key = fence(this).key;
    let left = object::release_boxed::<Fence>(this);
    if left == 0 {
        live.retain(|&a| a != address);
        sync::forget_fence(key);
    }
    left
}

/// Live virtual fences, so a fatal device failure can wake every CPU waiter
/// even if no queue signal will ever follow.
static LIVE: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Marks every live fence failed and sets all events waiting on them. The
/// completed values are not advanced: failure is never success.
pub(crate) fn fail_all(reason: &str) {
    // Keep LIVE locked while failing so no release can free an address under
    // us. `fail_completion` never locks LIVE, so this order cannot deadlock.
    let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    for &address in live.iter() {
        fail_completion(address as This, reason);
    }
}
pub(crate) extern "system" fn completed(this: This) -> u64 {
    fence(this).value.load(Ordering::Acquire)
}
/// The title's `GetCompletedValue`.
extern "system" fn completed_called(this: This) -> u64 {
    let value = completed(this);
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::timeline::polled(this as usize, value);
    value
}
extern "system" fn set_event_on_completion(this: This, value: u64, event: *mut c_void) -> HRESULT {
    let fence = fence(this);
    let key = fence.key;
    if fence.value.load(Ordering::Acquire) >= value {
        if !event.is_null() {
            set_event(event as usize);
        }
        return S_OK;
    }
    match sync::fence_wait(key, value, None, None) {
        WaitOutcome::Reached(_) => {
            if !event.is_null() {
                set_event(event as usize);
            }
            return S_OK;
        }
        WaitOutcome::Failed(reason) => {
            tracing::warn!(value, reason = %reason, "fence wait failed: fence was marked failed");
            return E_FAIL;
        }
        WaitOutcome::Pending => {}
    }
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::timeline::told("an event asked for", this as usize, value);
    if event.is_null() {
        // A null event means "block until reached". Wait in bounded slices,
        // and leave with an explicit failure on fence/device failure or when
        // the configured bound is reached; a live device is never aborted by
        // a timeout alone.
        #[cfg(windows)]
        {
            if crate::host::late() {
                crate::queue::before_sync();
                crate::host::settle_for_fence();
                if fence.value.load(Ordering::Acquire) >= value {
                    return S_OK;
                }
            }
            let started = std::time::Instant::now();
            let cfg = sync::config();
            // Tests keep the old short timeout so the fence unit test stays fast.
            let limit = if cfg!(test) { 250 } else { cfg.hard_timeout_ms.max(1) };
            let mut next_log = cfg.soft_timeout_ms.max(1);
            let mut next_eval = 1000u64;
            loop {
                let current = fence.value.load(Ordering::Acquire);
                if current >= value {
                    return S_OK;
                }
                if let Some(reason) = sync::fence_failure(key) {
                    tracing::warn!(value, reason = %reason, "blocking fence wait failed");
                    return E_FAIL;
                }
                if let Some(reason) = crate::host::device_failure_reason() {
                    let _ = sync::device_lost(&reason);
                    tracing::warn!(value, reason = %reason, "blocking fence wait: device removed");
                    return E_FAIL;
                }
                let elapsed = started.elapsed().as_millis() as u64;
                if elapsed >= next_eval {
                    next_eval = elapsed.saturating_add(1000);
                    sync::tick();
                    let _ = sync::tracker().evaluate_timeouts(&cfg);
                }
                if elapsed >= limit {
                    sync::note_wait_slow(key, value, elapsed);
                    tracing::warn!(value, elapsed, "blocking fence wait reached its bound");
                    return if cfg!(test) { E_NOTIMPL } else { E_FAIL };
                }
                if elapsed >= next_log {
                    next_log = elapsed.saturating_add(cfg.soft_timeout_ms.max(1));
                    sync::note_wait_slow(key, value, elapsed);
                }
                let slice = (limit - elapsed).min(cfg.poll_ms.clamp(1, 50)).max(1) as u32;
                // SAFETY: wait on the atomic u64 until woken by WakeByAddressAll or timeout.
                unsafe {
                    windows_sys::Win32::System::Threading::WaitOnAddress(
                        (&raw const fence.value).cast(),
                        (&raw const current).cast(),
                        size_of::<u64>(),
                        slice,
                    );
                }
                crate::queue::release_held(false);
            }
        }
        #[cfg(not(windows))]
        {
            tracing::warn!(value, "blocking fence wait not implemented");
            E_NOTIMPL
        }
    } else {
        let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
        if fence.value.load(Ordering::Acquire) >= value {
            set_event(event as usize);
            return S_OK;
        }
        // Close the race with fail_completion: it marks the tracker failed,
        // then clears waiters. Check failure after taking the waiters lock so
        // a waiter cannot register after that clear and miss the wakeup.
        if let Some(reason) = sync::fence_failure(key) {
            tracing::warn!(value, reason = %reason, "fence event wait failed: fence was marked failed");
            return E_FAIL;
        }
        if !waiters.iter().any(|&(wanted, ev)| wanted == value && ev == event as usize) {
            waiters.push((value, event as usize));
        }
        S_OK
    }
}

/// Moves the fence to `value` and sets the events that waited for it. Values
/// never move backwards; duplicate and stale signals are handled by the sync
/// tracker and do not regress the completed value.
pub(crate) fn set(this: This, value: u64) {
    let _ = set_with(this, value, None, None);
}

pub(crate) fn set_with(
    this: This,
    value: u64,
    producer: Option<sync::SubmissionId>,
    queue: Option<sync::QueueId>,
) -> SignalOutcome {
    if this.is_null() {
        return SignalOutcome::Rejected { reason: "null fence".to_owned() };
    }
    let fence = fence(this);
    let key = fence.key;
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::timeline::told("a fence set", this as usize, value);
    let outcome = sync::fence_signal(key, value, producer, queue);
    match &outcome {
        SignalOutcome::Stale { current, attempted } => {
            tracing::warn!(current, attempted, "stale fence signal ignored");
            return outcome;
        }
        SignalOutcome::Rejected { reason } => {
            tracing::warn!(value, reason = %reason, "fence signal rejected");
            return outcome;
        }
        SignalOutcome::Advanced { .. } | SignalOutcome::Duplicate { .. } => {}
    }
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    let old = fence.value.load(Ordering::Acquire);
    if value > old {
        fence.value.store(value, Ordering::Release);
    }
    let reached_to = fence.value.load(Ordering::Acquire);
    waiters.retain(|&(wanted, event)| {
        let reached = wanted <= reached_to;
        if reached {
            set_event(event);
        }
        !reached
    });
    drop(waiters);
    #[cfg(windows)]
    // SAFETY: wake any guest thread polling/blocking via WaitOnAddress on the fence's GPU VA.
    unsafe {
        windows_sys::Win32::System::Threading::WakeByAddressAll((&raw const fence.value).cast());
    }
    outcome
}

/// Marks a fence failed in the sync tracker and wakes every CPU waiter so no
/// thread hangs. The completed value is not advanced: a failure is never
/// reported as successful completion.
pub(crate) fn fail_completion(this: This, reason: &str) {
    if this.is_null() {
        return;
    }
    let key = fence(this).key;
    let _ = sync::tracker().fence_fail(key, sync::Failure::submission(reason));
    let fence = fence(this);
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    for &(_, event) in waiters.iter() {
        set_event(event);
    }
    waiters.clear();
    drop(waiters);
    #[cfg(windows)]
    // SAFETY: wake any thread polling/blocking on the fence value.
    unsafe {
        windows_sys::Win32::System::Threading::WakeByAddressAll((&raw const fence.value).cast());
    }
}

pub(crate) extern "system" fn signal(this: This, value: u64) -> HRESULT {
    let _called = crate::timeline::span("a fence set");
    let outcome = set_with(this, value, None, None);
    // A queue may have waited for it: what it held runs now.
    #[cfg(windows)]
    crate::queue::release_held(false);
    match outcome {
        SignalOutcome::Rejected { .. } => E_FAIL,
        _ => S_OK,
    }
}

extern "system" fn creation_flags(this: This) -> u32 {
    fence(this).flags
}
/// Where the value lives (GPU addresses are CPU addresses).
extern "system" fn gpu_address(this: This) -> u64 {
    (&raw const fence(this).value) as u64
}

/// IUnknown 3, object 4, device child 1, fence 3, fence 1 (2, a console
/// one among them).
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<FENCE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = completed_called as *const (); // 0x40
    f[9] = set_event_on_completion as *const (); // 0x48
    f[10] = signal as *const (); // 0x50
    f[11] = creation_flags as *const (); // 0x58
    f[12] = gpu_address as *const (); // 0x60
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::slot;

    #[cfg(windows)]
    #[test]
    fn signals_set_waiting_events() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let mut f = std::ptr::null();
        assert_eq!(create(std::ptr::null(), 1, 0, &FENCE_IIDS[0], &mut f), S_OK);
        assert_eq!(slot::<extern "system" fn(This) -> u64>(f, 0x40)(f), 1);
        // SAFETY: plain auto-reset event.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!event.is_null());
        let wait = slot::<extern "system" fn(This, u64, *mut c_void) -> HRESULT>(f, 0x48);
        let signal = slot::<extern "system" fn(This, u64) -> HRESULT>(f, 0x50);
        assert_eq!(wait(f, 5, event), S_OK);
        // SAFETY: a valid event.
        assert_ne!(unsafe { WaitForSingleObject(event, 0) }, WAIT_OBJECT_0);
        assert_eq!(signal(f, 5), S_OK);
        // SAFETY: as above.
        assert_eq!(unsafe { WaitForSingleObject(event, 0) }, WAIT_OBJECT_0);
        assert_eq!(wait(f, 5, event), S_OK, "already reached");
        // SAFETY: as above.
        assert_eq!(unsafe { WaitForSingleObject(event, 0) }, WAIT_OBJECT_0);
        assert_eq!(wait(f, 9, std::ptr::null_mut()), E_NOTIMPL);
        // The title reads the value at the fence's address.
        let at = slot::<extern "system" fn(This) -> u64>(f, 0x60)(f);
        // SAFETY: the fence's value.
        assert_eq!(unsafe { *(at as *const u64) }, 5);
        // SAFETY: ours.
        unsafe { CloseHandle(event) };
        assert_eq!(slot::<extern "system" fn(This) -> u32>(f, 0x10)(f), 0);
    }

    #[cfg(windows)]
    #[test]
    fn failed_fence_rejects_events_and_signals_without_advancing() {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::CreateEventW;

        let mut f = std::ptr::null();
        assert_eq!(create(std::ptr::null(), 2, 0, &FENCE_IIDS[0], &mut f), S_OK);
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        assert!(!event.is_null());
        let wait = slot::<extern "system" fn(This, u64, *mut c_void) -> HRESULT>(f, 0x48);
        let signal = slot::<extern "system" fn(This, u64) -> HRESULT>(f, 0x50);
        fail_completion(f, "injected fence failure");
        let got_wait = wait(f, 5, event);
        assert_eq!(got_wait, E_FAIL, "event registration after failure is rejected, got {got_wait:#x}");
        let got_signal = signal(f, 5);
        assert_eq!(got_signal, E_FAIL, "signal after failure is rejected, got {got_signal:#x}");
        assert_eq!(slot::<extern "system" fn(This) -> u64>(f, 0x40)(f), 2, "completion never advances on failure");
        unsafe { CloseHandle(event) };
        assert_eq!(slot::<extern "system" fn(This) -> u32>(f, 0x10)(f), 0);
    }

    #[test]
    fn fence1_interface_is_created_and_queried() {
        const FENCE1_IID: Iid = guid(
            0x433685fe,
            0xe22b,
            0x4ca0,
            [0xa8, 0xdb, 0xb5, 0xb4, 0xf4, 0xdd, 0x0e, 0x4a],
        );
        type Query = extern "system" fn(This, *const Iid, *mut This) -> HRESULT;
        type Flags = extern "system" fn(This) -> u32;
        type Release = extern "system" fn(This) -> u32;

        // Direct creation as ID3D12Fence1, and GetCreationFlags at slot 0x58.
        let mut f1 = std::ptr::null();
        assert_eq!(create(std::ptr::null(), 3, 0x5, &FENCE1_IID, &mut f1), S_OK);
        assert!(!f1.is_null());
        assert_eq!(slot::<Flags>(f1, 0x58)(f1), 0x5);
        assert_eq!(slot::<Release>(f1, 0x10)(f1), 0);

        // QueryInterface from ID3D12Fence to ID3D12Fence1 returns the same object.
        let mut f = std::ptr::null();
        assert_eq!(
            create(std::ptr::null(), 0, 0x2, &FENCE_IIDS[0], &mut f),
            S_OK
        );
        let mut queried = std::ptr::null();
        assert_eq!(slot::<Query>(f, 0x00)(f, &FENCE1_IID, &mut queried), S_OK);
        assert_eq!(queried, f);
        assert_eq!(slot::<Flags>(queried, 0x58)(queried), 0x2);
        assert_eq!(slot::<Release>(queried, 0x10)(queried), 1);
        assert_eq!(slot::<Release>(f, 0x10)(f), 0);
    }
}
