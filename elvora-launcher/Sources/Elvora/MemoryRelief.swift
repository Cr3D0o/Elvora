import Darwin
import Foundation

/// Gives the launcher's own memory back to the Mac when the game needs it.
///
/// Elvora keeps a decoded-artwork cache and an allocator arena that stays large after big pages
/// were shown. Before an Xbox title starts, and while it runs, the launcher drops its caches and
/// returns the allocator's empty pages to the system (`malloc_zone_pressure_relief`), so the game
/// can use that memory instead. Nothing visible is torn down; the next view decodes again.
enum MemoryRelief {
    /// Frees the launcher's cached artwork, the URL cache and the allocator's unused pages.
    /// Returns the bytes the allocator gave back to the Mac.
    @MainActor
    @discardableResult
    static func giveBack() -> Int {
        URLCache.shared.removeAllCachedResponses()
        Artwork.shared.dropCache()
        return trimAllocator()
    }

    /// Returns the allocator's unused pages to the Mac without touching any cache.
    /// Returns the bytes given back.
    @discardableResult
    static func trimAllocator() -> Int {
        Int(malloc_zone_pressure_relief(nil, 0))
    }
}
