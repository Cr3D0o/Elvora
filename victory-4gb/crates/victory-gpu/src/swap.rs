//! Cold memory sent to the computer's swap file (`VICTORY_SWAP_OUT=1`).
//!
//! On an 8 GB Mac under Rosetta the title's CPU-side memory fills physical
//! memory. The card's resources (Metal textures and buffers) cannot be
//! swapped, so a world load ends in Metal's `Insufficient Memory` while the
//! computer's memory manager is still paging out cold CPU pages on its own,
//! too slowly for the card's next big allocation.
//!
//! This makes the manager page the title's cold pages out to swap at once
//! while free RAM is low ([`crate::resource::ram_excess_now`]): it borrows a
//! block of memory the size of the shortfall (up to `VICTORY_SWAP_MAX_MB`,
//! 1024 MB by default), touches every page of it, holds it for a moment,
//! then gives it back. The borrowed pages are the newest in memory, so the
//! manager takes the oldest pages first, which are the title's cold ones,
//! writes them to the swap file, and keeps them there until they are read
//! again. The pages the block gives back then stay free for the card's
//! resources.
//!
//! A block never takes the last of the free RAM: it leaves at least
//! `VICTORY_SWAP_RESERVE_MB` (256 MB by default) available, which the title
//! and the card keep for allocations that come while the block is held. When
//! less than that plus room for a small block is left, the pass waits longer
//! before it tries again, up to half a minute.
//!
//! Rust only, with the Windows calls the rest of the engine uses: the block
//! comes from `VirtualAlloc`, its pages are touched and given back with
//! `VirtualFree`, and free memory is read with `GlobalMemoryStatusEx` (the
//! reading [`crate::resource`] measures low memory with). The passes run on
//! one background Rust thread (`swap-out`), so the title's frames never wait
//! for a pass, and a pass can still run while the title submits no frames
//! during a load. It looks at free RAM every half second; nothing stops it
//! short of the process ending. `VICTORY_SWAP_OUT=0` turns it off; it starts
//! only on a sweep that sees RAM low, and passes only while RAM is low.

#[cfg(windows)]
mod imp {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    /// Bytes one pass borrows at most, unless `VICTORY_SWAP_MAX_MB` says otherwise.
    const MOST_MIB: u64 = 1024;
    /// Free RAM a pass leaves for the title and the card, unless `VICTORY_SWAP_RESERVE_MB` says otherwise.
    const RESERVE_MIB: u64 = 256;
    /// One pass at most this often.
    const PASS_MS: u128 = 2_000;
    /// The longest a pass that could not borrow waits before another try.
    const COOL_MOST_MS: u128 = 30_000;
    /// How long the borrowed pages are held before they are given back.
    const HOLD_MS: u64 = 250;
    /// Pages are touched one in this many bytes (the console's 64 KiB pages
    /// are cut from the computer's 4 KiB ones).
    const TOUCH: usize = 4096;
    /// A pass borrows no block smaller than this.
    const LEAST: u64 = 64 << 20;
    /// How often the `swap-out` thread looks at free RAM.
    const POLL_MS: u64 = 500;

    /// `VICTORY_SWAP_OUT=1` (default off).
    fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_SWAP_OUT").is_some_and(|v| v != "0"))
    }

    /// A positive MB setting from the environment (capped at 1 TiB, so the shift cannot overflow), else `default`.
    fn mib_setting(name: &str, default: u64) -> u64 {
        std::env::var(name)
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(default)
            .min(1 << 20)
            << 20
    }

    /// Bytes one pass borrows at most: `VICTORY_SWAP_MAX_MB` (1024 when unset or not a positive number).
    fn most_bytes() -> u64 {
        static MOST: OnceLock<u64> = OnceLock::new();
        *MOST.get_or_init(|| mib_setting("VICTORY_SWAP_MAX_MB", MOST_MIB))
    }

    /// Free RAM kept for the title during a pass: `VICTORY_SWAP_RESERVE_MB` (256 when unset or not a positive number).
    fn reserve_bytes() -> u64 {
        static RESERVE: OnceLock<u64> = OnceLock::new();
        *RESERVE.get_or_init(|| mib_setting("VICTORY_SWAP_RESERVE_MB", RESERVE_MIB))
    }

    /// RAM free on the computer now, in bytes (`GlobalMemoryStatusEx`).
    fn free_ram() -> u64 {
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: a valid out structure of the size given.
        if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
            return 0;
        }
        m.ullAvailPhys
    }

    #[derive(Default)]
    struct State {
        last_pass: Option<Instant>,
        cool_ms: u128,
        passes: u64,
        borrowed_bytes: u64,
    }

    /// What one pass did: bytes borrowed (0: no block could be had), free RAM
    /// before and after, and the microseconds touching and holding took.
    #[derive(Debug, Clone, Copy)]
    struct Pass {
        borrowed: u64,
        free_before: u64,
        free_after: u64,
        touch_us: u64,
        hold_us: u64,
    }

    /// Borrows up to `want` bytes plus a quarter more (up to 256 MiB), but
    /// never more than leaves [`reserve_bytes`] of the free RAM free, touches
    /// every page, holds it [`HOLD_MS`], and gives it back. `None` when that
    /// leaves no room for a block of at least [`LEAST`] bytes.
    fn squeeze(want: u64) -> Option<Pass> {
        let before = free_ram();
        let room = before.saturating_sub(reserve_bytes());
        let mut size = want.saturating_add((want >> 2).min(256 << 20)).min(room) & !((1 << 20) - 1);
        loop {
            if size < LEAST {
                return None;
            }
            // SAFETY: a fresh read-write allocation, freed below or when a
            // smaller one is tried; nothing else names it.
            let at = unsafe { VirtualAlloc(std::ptr::null(), size as usize, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as *mut u8;
            if at.is_null() {
                size = (size / 2) & !((1 << 20) - 1);
                continue;
            }
            let began = Instant::now();
            let mut i = 0usize;
            while i < size as usize {
                // SAFETY: `i` is inside the allocation; the write makes the
                // page resident (a zero page is mapped copy-on-write).
                unsafe { at.add(i).write_volatile(1) };
                i += TOUCH;
            }
            let touch_us = began.elapsed().as_micros() as u64;
            let holding = Instant::now();
            std::thread::sleep(Duration::from_millis(HOLD_MS));
            let hold_us = holding.elapsed().as_micros() as u64;
            // SAFETY: the allocation from above, whole (size 0 and MEM_RELEASE).
            unsafe { VirtualFree(at as *mut std::ffi::c_void, 0, MEM_RELEASE) };
            return Some(Pass { borrowed: size, free_before: before, free_after: free_ram(), touch_us, hold_us });
        }
    }

    /// Decides and runs one pass now: with `excess` bytes wanted (0: RAM is
    /// not low), no sooner than [`PASS_MS`] after the last, and longer after a
    /// pass that could not borrow. Logs what it did. Returns the pass, if any.
    fn step(state: &mut State, excess: u64, now: Instant) -> Option<Pass> {
        if excess == 0 {
            return None;
        }
        if let Some(last) = state.last_pass
            && now.duration_since(last).as_millis() < state.cool_ms.max(PASS_MS)
        {
            return None;
        }
        state.last_pass = Some(now);
        state.passes += 1;
        let want = excess.min(most_bytes());
        match squeeze(want) {
            Some(p) => {
                state.cool_ms = PASS_MS;
                state.borrowed_bytes = state.borrowed_bytes.saturating_add(p.borrowed);
                tracing::info!(
                    excess_mib = excess >> 20,
                    want_mib = want >> 20,
                    borrowed_mib = p.borrowed >> 20,
                    free_before_mib = p.free_before >> 20,
                    free_after_mib = p.free_after >> 20,
                    reserve_mib = reserve_bytes() >> 20,
                    touch_ms = p.touch_us / 1000,
                    hold_ms = p.hold_us / 1000,
                    total_borrowed_mib = state.borrowed_bytes >> 20,
                    passes = state.passes,
                    "cold memory pushed to swap: borrowed RAM pages touched and given back (VICTORY_SWAP_OUT=1)"
                );
                Some(p)
            }
            None => {
                // Too little free RAM to leave the reserve and still borrow a
                // useful block (or no block could be had): wait longer before
                // the next try.
                state.cool_ms = (state.cool_ms.max(PASS_MS) * 2).min(COOL_MOST_MS);
                tracing::info!(
                    excess_mib = excess >> 20,
                    free_mib = free_ram() >> 20,
                    reserve_mib = reserve_bytes() >> 20,
                    passes = state.passes,
                    cool_ms = state.cool_ms as u64,
                    "cold memory pushed to swap: no room for a pass now, next try later (VICTORY_SWAP_OUT=1)"
                );
                None
            }
        }
    }

    /// The `swap-out` thread: every half second reads the shortfall and runs a
    /// pass when RAM is low and the clock allows.
    fn worker() {
        static STATE: Mutex<State> = Mutex::new(State { last_pass: None, cool_ms: 0, passes: 0, borrowed_bytes: 0 });
        loop {
            std::thread::sleep(Duration::from_millis(POLL_MS));
            let excess = crate::resource::ram_excess_now();
            let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
            step(&mut state, excess, Instant::now());
        }
    }

    /// Makes the computer's memory manager send cold pages of this process
    /// to swap while RAM is low. Starts the background `swap-out` thread the
    /// first time a sweep sees RAM low (`excess` above 0). Does nothing
    /// unless [`on`].
    pub(crate) fn page_out(excess: u64) {
        if excess == 0 || !on() {
            return;
        }
        static STARTED: OnceLock<()> = OnceLock::new();
        STARTED.get_or_init(|| {
            let _ = std::thread::Builder::new()
                .name("swap-out".to_owned())
                .spawn(worker);
        });
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn squeeze_borrows_then_gives_the_pages_back() {
            let before = free_ram();
            let pass = squeeze(64 << 20).expect("a 64 MiB want has room for a block");
            eprintln!(
                "squeeze: {pass:?} free_before={} MiB free_after={} MiB",
                before >> 20,
                pass.free_after >> 20
            );
            assert!(pass.borrowed >= LEAST, "a block was borrowed (or shrank to the least)");
            assert!(pass.free_after + (8 << 20) >= pass.free_before, "the borrowed pages came back to the free pool");
        }

        #[test]
        fn squeeze_keeps_the_reserve_free() {
            let before = free_ram();
            let reserve = reserve_bytes();
            if before < reserve + (256 << 20) {
                return; // not enough free RAM here to check the clamp
            }
            let pass = squeeze(4 << 30).expect("a huge want is clamped to the room above the reserve");
            assert!(
                pass.borrowed + reserve <= before + (32 << 20),
                "borrowed {} MiB with {} MiB free and a {} MiB reserve",
                pass.borrowed >> 20,
                before >> 20,
                reserve >> 20
            );
        }

        #[test]
        fn step_passes_only_while_ram_is_low_and_paced() {
            let mut state = State::default();
            let now = Instant::now();
            assert!(step(&mut state, 0, now).is_none(), "no pass while RAM is not low");
            let first = step(&mut state, 64 << 20, now).expect("a pass when RAM is low and there is room");
            assert!(first.borrowed >= LEAST);
            assert!(step(&mut state, 64 << 20, now + Duration::from_millis(500)).is_none(), "no second pass within the pause");
            assert!(step(&mut state, 64 << 20, now + Duration::from_millis(PASS_MS as u64 + 100)).is_some(), "a pass after the pause");
            assert_eq!(state.passes, 2);
        }

        #[test]
        fn step_waits_longer_after_a_pass_with_no_room() {
            let mut state = State::default();
            let now = Instant::now();
            assert!(step(&mut state, 16 << 20, now).is_none(), "a 20 MiB block is under the least");
            assert_eq!(state.passes, 1, "the try still counts");
            assert!(step(&mut state, 64 << 20, now + Duration::from_millis(3_000)).is_none(), "the pause doubled after the try");
            assert!(step(&mut state, 64 << 20, now + Duration::from_millis(4_100)).is_some(), "a pass once the longer pause is over");
        }
    }
}

#[cfg(windows)]
pub(crate) use imp::page_out;
