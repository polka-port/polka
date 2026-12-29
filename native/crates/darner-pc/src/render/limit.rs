//! How much of the card's memory the game may take, and what goes beside it when that is not enough (`docs/PC_RENDER.md`, "A limit for the card's
//! memory").
//!
//! Windows says what it gives us of the card. The player may want the game to stay under less ([`set_most`]). And with [`set_beside`] the textures of the
//! files go into ordinary memory where the card would come nearer than a tenth to that: the card reads them there over the bus, which is slow, but
//! what it draws into and its structures for rays keep their places. (Without it Windows chooses what goes, and brings it back late.)
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{D3D12_CPU_PAGE_PROPERTY_NOT_AVAILABLE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_CUSTOM, D3D12_MEMORY_POOL_L0};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

/// Bytes the player lets the game have (0: what Windows gives).
static MOST: AtomicU64 = AtomicU64::new(0);
static BESIDE: AtomicBool = AtomicBool::new(false);
/// So much stays free under the limit at the least.
const FREE: u64 = 512 << 20;
/// So much of the PC's memory, and of what Windows can promise of it, is left to others.
const OTHERS: u64 = 2 << 30;

/// The game is to stay under so many MiB of the card's memory; none: under what Windows gives it. Counts at once.
pub(crate) fn set_most(mib: Option<u64>) {
    let bytes = mib.unwrap_or(0) << 20;
    if MOST.swap(bytes, Relaxed) != bytes {
        tracing::info!("PC renderer: the card's memory: {}", mib.map_or("as much as Windows gives".into(), |mib| format!("{mib} MiB at the most")));
    }
}

/// The launcher's input also allows values between the choices in the game's menu.
pub(crate) fn from_launcher(value: &str) -> Option<u64> {
    value.trim().parse::<u64>().ok().filter(|n| (512..=u64::MAX >> 20).contains(n))
}

pub(crate) fn target_mib() -> Option<u64> {
    let bytes = MOST.load(Relaxed);
    (bytes != 0).then_some(bytes >> 20)
}

/// Textures of the files go into ordinary memory when the card's comes near its limit. Counts at once.
pub(crate) fn set_beside(on: bool) {
    if BESIDE.swap(on, Relaxed) != on {
        tracing::info!("PC renderer: textures go beside the card when its memory comes near the limit: {}", if on { "yes" } else { "no" });
    }
}

pub(crate) fn beside() -> bool {
    BESIDE.load(Relaxed)
}

const SIX_GIB: u64 = 6 << 30;
/// Long-lived heaps start filling before the world and the lighting arrive.
/// Keep their local share small from the first allocation. Most of the six
/// GiB is for render targets, rays, frame data and the driver.
pub(super) const LOCAL_TILES: u64 = 128 << 20;
const LOCAL_FILES: u64 = 64 << 20;

pub(super) fn file_target() -> Option<u64> {
    six_gib().then_some(LOCAL_FILES)
}

/// Local placement and the engine's streaming / lighting decision respectively.
/// The second may use the PC's memory too. Never exceed what Windows gives.
fn budgets(bytes: u64, most: u64, beside: bool) -> [u64; 2] {
    let local = if most == 0 { bytes } else { bytes.min(most) };
    [local, if most == SIX_GIB && beside { bytes } else { local }]
}

pub(super) fn both(bytes: u64) -> [u64; 2] {
    budgets(bytes, MOST.load(Relaxed), beside())
}

pub(crate) fn of(bytes: u64) -> u64 {
    both(bytes)[0]
}

/// At the six GiB target make room also in the buffers' heaps. Only when placement
/// in ordinary memory is allowed. No other target changes how buffers are backed.
pub(crate) fn six_gib() -> bool {
    MOST.load(Relaxed) == SIX_GIB && beside()
}

/// A limit for where bytes go is not a smaller physical card. When the player
/// asks for six GiB with room beside the card, keep the original streaming and
/// lighting decisions. Windows' actual budget and the PC's own limits still apply.
pub(crate) fn for_detail(bytes: u64) -> u64 {
    both(bytes)[1]
}

/// What is left until textures go beside the card (below nought: what is over), with `used` bytes of a limit of `room`.
pub(super) fn left([used, room]: [u64; 2]) -> i64 {
    let line = room.saturating_sub((room / 10).max(FREE));
    line as i64 - used as i64
}

/// Memory of the PC's own that only the card uses.
pub(super) fn ordinary() -> D3D12_HEAP_PROPERTIES {
    D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_CUSTOM,
        CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_NOT_AVAILABLE,
        MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
        ..Default::default()
    }
}

/// Optional compiler jobs can overlap large driver allocations. Scale those back
/// before the caches are shed. Always leave a worker able to make progress.
pub(super) fn compile_width(threads: usize, left: Option<u64>) -> usize {
    let limit = match left.map(|b| b >> 30) {
        Some(0..=2) => 1,
        Some(3..=4) => 2,
        Some(5..=6) => 4,
        _ => usize::MAX,
    };
    threads.max(1).min(limit)
}

/// How much of the PC's memory is left, and of what Windows can promise of it: the less of both.
pub(crate) fn ordinary_left() -> Option<u64> {
    // SAFETY: a plain question with a structure that says how large it is.
    let said = unsafe {
        let mut all: MEMORYSTATUSEX = std::mem::zeroed();
        all.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        (GlobalMemoryStatusEx(&mut all) != 0).then_some(all)
    };
    said.map(|all| all.ullAvailPhys.min(all.ullAvailPageFile))
}

/// The two paths that can grow at the same time allocate in blocks of 4 and
/// 32 MiB. Leave room for one more block in addition to the host reserve.
/// Windows can also restrict GPU access to otherwise available system memory.
fn room_for(bytes: u64, host: Option<u64>, shared: Option<[u64; 2]>) -> Result<(), &'static str> {
    let available = host.ok_or("unknown available RAM or commit")?;
    if available < OTHERS + (32 << 20) || bytes > available - OTHERS - (32 << 20) {
        return Err("low available RAM or commit");
    }
    let [used, budget] = shared.ok_or("unknown non-local budget")?;
    let free = budget.saturating_sub(used);
    if free < FREE || bytes > free - FREE {
        return Err("low non-local budget");
    }
    Ok(())
}

/// Check before creating a heap, never for a stretch of an existing one.
/// On a refusal a required resource can still be made on the card.
pub(super) fn can_share(bytes: u64) -> Result<(), &'static str> {
    let host = ordinary_left();
    if six_gib() {
        room_for(bytes, host, super::card::memory_shared())
    } else if host.is_some_and(|left| left >= OTHERS && bytes <= left - OTHERS) {
        Ok(())
    } else {
        Err("not enough known RAM or commit")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reduce_background_compiles_without_starving_the_last_worker() {
        let left = |gib: u64| compile_width(14, Some(gib << 30));
        assert_eq!([0, 2, 3, 4, 5, 6, 7, 16].map(left), [1, 1, 2, 2, 4, 4, 14, 14]);
        assert_eq!(compile_width(1, Some(6 << 30)), 1);
        assert_eq!(compile_width(14, None), 14);
        assert_eq!(compile_width(0, Some(0)), 1);
    }

    #[test]
    fn six_gib_checks_ram_commit_and_non_local_room_before_sharing() {
        let block = 32 << 20;
        let host = OTHERS + 2 * block;
        let used = 3 << 30;
        let enough = [used, used + FREE + block];
        assert!(room_for(block, Some(host), Some(enough)).is_ok());
        assert!(room_for(block, Some(host - 1), Some(enough)).is_err());
        assert!(room_for(block, None, Some(enough)).is_err());
        assert!(room_for(block, Some(host), None).is_err());
        assert!(room_for(block, Some(host), Some([used + 1, enough[1]])).is_err());
        assert!(room_for(block, Some(host), Some([used, 0])).is_err());
        assert!(room_for(u64::MAX, Some(u64::MAX), Some(enough)).is_err());
    }

    #[test]
    fn six_gib_limits_placement_and_keeps_the_players_detail() {
        const GIB: u64 = 1 << 30;
        assert_eq!(budgets(15 * GIB, SIX_GIB, true), [SIX_GIB, 15 * GIB]);
        assert_eq!(budgets(5 * GIB, SIX_GIB, true), [5 * GIB; 2]);
        assert_eq!(budgets(0, SIX_GIB, true), [0; 2]);
        assert_eq!(budgets(15 * GIB, SIX_GIB, false), [SIX_GIB; 2]);
        assert_eq!(budgets(15 * GIB, 8 * GIB, true), [8 * GIB; 2]);
        assert_eq!(budgets(15 * GIB, 0, true), [15 * GIB; 2]);
    }

    #[test]
    fn card_limit_in_mib_is_checked_before_conversion() {
        assert_eq!(from_launcher(" 6144 "), Some(6144));
        assert_eq!(from_launcher("6900"), Some(6900));
        assert_eq!(from_launcher("512"), Some(512));
        assert_eq!(from_launcher("511"), None);
        assert_eq!(from_launcher("17592186044416"), None);
    }

    #[test]
    fn a_tenth_stays_free_and_half_a_gigabyte_at_the_least() {
        const GIB: u64 = 1 << 30;
        assert_eq!(left([4 * GIB, 10 * GIB]), 5 * GIB as i64);
        assert_eq!(left([4 * GIB, 4 * GIB]), -(FREE as i64));
        assert_eq!(left([GIB, 0]), -(GIB as i64));
    }
}
