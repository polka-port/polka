//! GPL-3.0-or-later. Runs immediately after the title gather on its graphics list.
use super::*;

const A: u64 = 0x2dc3_64df_5d32_78b8;
const B: u64 = 0x940c_2635_dc13_12f4;
/// The title's pass that shades by its cache of light: its table names the cache (after larp-more-better 0.9.0, draw.rs capture_live_ic).
const CACHE: u64 = 0xb957_ea3d_2463_8c72;
const GI: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/gi.dxil"));
const GI_SINGLE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/gi_single.dxil"));
static PSO: OnceLock<Result<ID3D12PipelineState,String>> = OnceLock::new();

fn single_frame(asked: bool, reuse: bool, far: bool) -> bool {
    asked && !reuse && !far
}

/// Select a compiled program only for an explicitly requested, one-frame gather.
/// History and far misses shaded from the cache require the general program.
fn single_program(mode: &str, history: bool, far: bool) -> Option<&'static [u8]> {
    if history || far { return None; }
    match mode.trim() {
        "1" => Some(GI_SINGLE),
        "tiles" => Some(include_bytes!(concat!(env!("OUT_DIR"), "/gi_tiles.dxil"))),
        "layers" => Some(include_bytes!(concat!(env!("OUT_DIR"), "/gi_layers.dxil"))),
        "rows" => Some(include_bytes!(concat!(env!("OUT_DIR"), "/gi_rows.dxil"))),
        "both" => Some(include_bytes!(concat!(env!("OUT_DIR"), "/gi_both.dxil"))),
        _ => None,
    }
}

#[cfg(test)]
#[test]
fn single_modes_require_a_gather_without_history_or_far_misses() {
    let mut seen = Vec::new();
    for mode in ["1", "tiles", "layers", "rows", "both"] {
        let code = single_program(mode, false, false).expect("compiled variant");
        assert_eq!(code.get(..4), Some(b"DXBC".as_slice()));
        assert_ne!(code, GI);
        assert!(!seen.contains(&code));
        seen.push(code);
        assert!(single_program(mode, true, false).is_none());
        assert!(single_program(mode, false, true).is_none());
    }
    for mode in ["", "0", "on", "other"] {
        assert!(single_program(mode, false, false).is_none());
    }
}

#[cfg(test)]
#[test]
fn single_frame_keeps_the_other_gather_modes() {
    for bits in 0..8 {
        assert_eq!(single_frame(bits & 1 != 0, bits & 2 != 0, bits & 4 != 0), bits == 1);
    }
}

// Keep the first 64 KiB for the lens and mirror packets. One count per 64 groups
// followed by one record for every possible lane, including a padded last block.
// The game's indirect argument can be larger than 65,535 (e.g. 106,432 + 8,768).
// Bound both passes by 14,400 tiles times eight groups. Guard Y and Z in both shaders.
pub(super) const QUEUE_BYTES: u64 = 65536 + 8192 + 115200 * 32 * 48;

fn can_queue(asked: bool, history: bool, far: bool, preview: bool, check: bool) -> bool {
    single_frame(asked, history, far) && !preview && !check
}

struct Programs {
    trace: &'static [u8],
    shade: &'static [u8],
    columns: u32,
}

// The two shaders must agree on the layout of every 96 KiB block.
// Compile each pair with matching defines in build.rs and select it as a unit.
fn queue_programs(mode: &str) -> Option<Programs> {
    macro_rules! pair {
        ($suffix:literal) => {
            Some(Programs {
                trace: include_bytes!(concat!(env!("OUT_DIR"), "/gi_trace", $suffix, ".dxil")),
                shade: include_bytes!(concat!(env!("OUT_DIR"), "/gi_shade", $suffix, ".dxil")),
                columns: 64,
            })
        };
    }
    macro_rules! packet {
        ($trace:literal) => { packet!($trace, "", 64) };
        ($trace:literal, $shade:literal, $columns:literal) => {
            Some(Programs {
                trace: include_bytes!(concat!(env!("OUT_DIR"), "/gi_trace_", $trace, ".dxil")),
                shade: include_bytes!(concat!(env!("OUT_DIR"), "/gi_shade", $shade, ".dxil")),
                columns: $columns,
            })
        };
    }
    match mode {
        "1" => pair!(""),
        "packets" => packet!("packets"),
        "sectors" => packet!("sectors"),
        "packet-layers" => packet!("packet_layers"),
        "packet-sun" => packet!("packet_layers", "_sun", 64),
        "packet-strips" => packet!("packet_layers", "_strips", 16),
        "packet-strips-sun" => packet!("packet_layers", "_strips_sun", 16),
        "packet-wave" => packet!("packet_wave"),
        "packet-adjacent" => packet!("packet_adjacent"),
        "materials" => packet!("materials"),
        "tiles" => pair!("_tiles"),
        "planes" => pair!("_planes"),
        "mix" => pair!("_mix"),
        "layers" => pair!("_layers"),
        "light" => pair!("_light"),
        "split" => pair!("_split"),
        "far" => pair!("_far"),
        "far-mix" => pair!("_far_mix"),
        _ => None,
    }
}

fn local_program(mode: &str, four_rows: bool, history: bool, far: bool, preview: bool, check: bool) -> Option<&'static [u8]> {
    if !can_queue(four_rows, history, far, preview, check) {
        return None;
    }
    match mode.trim() {
        "local" => Some(include_bytes!(concat!(env!("OUT_DIR"), "/gi_local.dxil"))),
        "local-sun" => Some(include_bytes!(concat!(env!("OUT_DIR"), "/gi_local_sun.dxil"))),
        "local-layers" => Some(include_bytes!(concat!(env!("OUT_DIR"), "/gi_local_layers.dxil"))),
        _ => None,
    }
}

#[cfg(test)]
#[test]
fn local_bounce_needs_four_rows_and_no_history_or_debug_passes() {
    let mut programs = Vec::new();
    for mode in ["local", "local-sun", "local-layers"] {
        let compiled = local_program(mode, true, false, false, false, false).expect("local gather program");
        assert_eq!(compiled.get(..4), Some(b"DXBC".as_slice()));
        assert_ne!(compiled, GI_SINGLE);
        assert!(!programs.contains(&compiled));
        programs.push(compiled);
        assert!(single_program(mode, false, false).is_none());
        assert!(queue_programs(mode).is_none());
        for i in 0..32 {
            let test = local_program(mode, i & 1 != 0, i & 2 != 0, i & 4 != 0, i & 8 != 0, i & 16 != 0);
            assert_eq!(test.is_some(), i == 1);
        }
    }
    for other in ["", "1", "packets", "materials", "local-other"] {
        assert!(local_program(other, true, false, false, false, false).is_none());
    }
}

fn queue_mode() -> &'static str {
    static MODE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    MODE.get_or_init(|| std::env::var("POLKA_PT_GI_QUEUE").unwrap_or_default()).trim()
}

pub(super) fn queue_wanted() -> bool {
    let asked = queue_programs(queue_mode()).is_some();
    let check = std::env::var("POLKA_PT_GI_CHECK").is_ok_and(|v| v.trim() == "1");
    enabled() && can_queue(asked, reuse(), cache_far(), viewing(), check)
}

pub(super) struct Queue {
    clear: ID3D12PipelineState,
    trace: ID3D12PipelineState,
    shade: ID3D12PipelineState,
    columns: u32,
}

fn queue_fits(mode: &str, four_rows: bool) -> bool {
    !matches!(mode, "packets" | "materials" | "sectors" | "packet-layers" | "packet-wave" | "packet-adjacent" | "packet-sun" | "packet-strips" | "packet-strips-sun") || four_rows
}

impl Queue {
    pub(super) fn new(device: &ID3D12Device, root: &ID3D12RootSignature) -> Result<Self, String> {
        let compile = |name: &str, code: &[u8]| {
            raw::pipeline(device, root, code).map_err(|why| format!("GI {name}: {why}"))
        };
        let mode = queue_mode();
        let programs = queue_programs(mode).ok_or("unknown GI queue mode")?;
        let stages = Self {
            clear: compile("clear", include_bytes!(concat!(env!("OUT_DIR"), "/gi_clear.dxil")))?,
            trace: compile("trace", programs.trace)?,
            shade: compile("shade", programs.shade)?,
            columns: programs.columns,
        };
        tracing::info!("PT GI queue mode={mode}");
        Ok(stages)
    }
}

#[cfg(test)]
#[test]
fn queued_hits_have_matching_stages() {
    let mut stages = Vec::new();
    for key in ["1", "tiles", "planes", "mix", "layers", "light", "split", "far", "far-mix"] {
        let p = queue_programs(key).unwrap();
        for stage in [p.trace, p.shade] {
            assert!(stage.starts_with(b"DXBC"));
            assert!(!stages.contains(&stage));
            stages.push(stage);
        }
    }
    for key in ["packets", "materials", "sectors", "packet-layers", "packet-wave", "packet-adjacent"] {
        let packets = queue_programs(key).unwrap();
        assert!(packets.trace.starts_with(b"DXBC"));
        assert!(!stages.contains(&packets.trace));
        stages.push(packets.trace);
        assert_eq!(packets.shade, queue_programs("1").unwrap().shade);
        assert!(!queue_fits(key, false));
        assert!(queue_fits(key, true));
    }
    assert!(queue_fits("1", false));
    for key in ["", "0", "both", "unknown"] {
        assert!(queue_programs(key).is_none());
    }
}

#[cfg(test)]
#[test]
fn queued_materials_keep_the_source_lane_for_every_hit() {
    for spread in [0, 1, 5, 16, 33] {
        for valid in 0..=128usize {
            let mut counts = [0usize; 16];
            let mut jobs = Vec::new();
            for i in 0..valid {
                let lane = (i * 73 + 5) % 128;
                let material = (spread * lane + 11) % 16384;
                let part = material / 2;
                let base = (material - part) | (7 << 14);
                let bin = (base + part) & 15;
                assert_eq!(bin, material & 15);
                jobs.push((lane, bin, counts[bin]));
                counts[bin] += 1;
            }
            let mut result = [None; 128];
            for (lane, bin, at) in jobs {
                let slot = counts[..bin].iter().sum::<usize>() + at;
                assert!(slot < valid);
                assert!(result[slot].replace(lane).is_none());
            }
            assert!(result[..valid].iter().all(Option::is_some));
            assert!(result[valid..].iter().all(Option::is_none));
        }
    }
}

#[cfg(test)]
#[test]
fn queued_packets_share_one_reservation_per_bin_of_a_wave() {
    let adjacent = |octant: usize| octant ^ (octant >> 1) ^ (octant >> 2);
    let mut order = [0usize; 8];
    for octant in 0..8 {
        order[adjacent(octant)] = octant;
    }
    assert_eq!(order, [0, 1, 3, 2, 6, 7, 5, 4]);
    for i in 0..8 {
        assert_eq!((order[i] ^ order[(i + 1) & 7]).count_ones(), 1);
    }

    let mut seed = 1037u32;
    for sample in 0..1024 {
        let mut masks = [[0u32; 8]; 4];
        let mut active = [false; 128];
        for i in 0..128 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let bucket = if sample < 4 { 0 } else { adjacent((seed >> 29) as usize) };
            active[i] = match sample {
                0 => false,
                1 => true,
                2 => i == 31 || i == 127,
                3 => i % 32 != 31,
                _ => (seed & 127) <= sample % 128,
            };
            if active[i] {
                masks[i / 32][bucket] |= 1 << (i % 32);
            }
        }
        let mut next = [0usize; 8];
        let mut placed = Vec::new();
        // Vary which wave is first at each counter.
        for bin in 0..8 {
            for offset in 0..4 {
                let wave = (offset + sample as usize + bin) % 4;
                let mask = masks[wave][bin];
                if mask == 0 { continue; }
                let leader = mask.trailing_zeros() as usize;
                assert!(active[wave * 32 + leader]);
                let start = next[bin];
                next[bin] += mask.count_ones() as usize;
                for lane in 0..32 {
                    if mask & (1 << lane) == 0 { continue; }
                    let rank = (mask & ((1u32 << lane) - 1)).count_ones() as usize;
                    placed.push((bin, start + rank, 32 * wave + lane));
                }
            }
        }
        let mut slots = [false; 128];
        let mut seen = [false; 128];
        for (bin, rank, source) in placed {
            let i = next[..bin].iter().sum::<usize>() + rank;
            assert!(!slots[i] && !seen[source]);
            slots[i] = true;
            seen[source] = true;
        }
        assert_eq!(seen, active);
        let total = active.iter().filter(|&&p| p).count();
        assert!(slots[..total].iter().all(|&p| p) && !slots[total..].iter().any(|&p| p));
    }
}

#[cfg(test)]
#[test]
fn queued_packets_never_leave_the_original_block() {
    for column in 0..28800u32 {
        let first = column << 2;
        assert_eq!(first >> 6, (first + 3) >> 6);
        assert!((first + 3) >> 6 < 1800);
    }

    // Each sector is one eighth of the 24-bit integer sent to random01.
    for sector in 0..8u32 {
        for bits in [sector << 21, ((sector + 1) << 21) - 1] {
            let angle = bits as f32 * (1.0 / 16777216.0);
            assert_eq!((angle * 8.0) as u32, sector);
        }
    }

    // The order within a bin comes from shared atomics. Try
    // alternating lanes as well as groups where all rays go one way.
    for spread in [0, 1, 5, 7, 8, 19] {
        for valid in 0..=128usize {
            let mut counts = [0; 8];
            let mut slots = [None; 128];
            let bin = |i: usize| (i * spread) & 7;
            for i in 0..valid {
                counts[bin(i)] += 1usize;
            }
            let mut next = [0usize; 8];
            for i in (0..valid).rev() {
                let j = bin(i);
                let rank = counts[..j].iter().sum::<usize>() + next[j];
                next[j] += 1;
                assert!(slots[rank].replace(i).is_none());
            }
            assert!(slots.iter().take(valid).all(Option::is_some));
            assert!(slots.iter().skip(valid).all(Option::is_none));
            assert!(slots[..valid].windows(2).all(|p| bin(p[0].unwrap()) <= bin(p[1].unwrap())));
        }
    }
}

#[cfg(test)]
#[test]
fn queued_hits_in_strips_visit_each_hit_and_nothing_past_it() {
    for mode in ["packet-sun", "packet-strips", "packet-strips-sun"] {
        let stages = queue_programs(mode).unwrap();
        assert!(!queue_fits(mode, false));
        assert!(queue_fits(mode, true));
        assert_eq!(stages.trace, queue_programs("packet-layers").unwrap().trace);
        assert_ne!(stages.shade, queue_programs("packet-layers").unwrap().shade);
        assert_eq!(stages.columns, if mode == "packet-sun" { 64 } else { 16 });
    }
    assert_eq!(queue_programs("packet-layers").unwrap().columns, 64);
    assert_eq!(queue_programs("1").unwrap().columns, 64);
    for count in 0..=2048 {
        let mut visits = [0u8; 2048];
        for x in 0..16 {
            let mut j = x;
            let mut rounds = 0;
            while j * 32 < count {
                for lane in 0..32 {
                    let hit = 32 * j + lane;
                    if hit < count {
                        visits[hit] += 1;
                    }
                }
                j += 16;
                rounds += 1;
            }
            assert!(rounds <= 4);
        }
        assert!(visits[..count].iter().all(|&v| v == 1));
        assert!(visits[count..].iter().all(|&v| v == 0));
    }
}

#[cfg(test)]
#[test]
fn queued_hits_at_both_ends_leave_only_the_middle_empty() {
    for mask in [0u32, u32::MAX, 0x5555_5555, 0xfc02_a143] {
        for groups in [0, 1, 2, 37, 63, 64] {
            let mut counts = 0u32;
            let mut written = [None; 2048];
            for wave in 0..groups {
                let active = if wave % 3 == 0 && mask != 0 && mask != u32::MAX { 0xc3ec_f603u32 } else { u32::MAX };
                let facing = active & mask.rotate_left(wave);
                let front = facing.count_ones();
                let back = active.count_ones() - front;
                let base = counts;
                counts += front | (back << 16);
                for lane in 0..32 {
                    let one = 1u32 << lane;
                    if one & active == 0 { continue; }
                    let ahead = (facing & (one - 1)).count_ones();
                    let behind = (active & (one - 1)).count_ones() - ahead;
                    let i = if one & facing != 0 { (base & 65535) + ahead } else { 2047 - ((base >> 16) + behind) };
                    assert!(written[i as usize].replace(one & facing != 0).is_none());
                }
            }
            for i in 0..2048u32 {
                // The far queue also uses this test to tell which fields
                // of a record are present. Never read colour from a ray.
                let front = i < (counts & 65535);
                let back = i + (counts >> 16) >= 2048;
                assert!(!(front && back));
                assert_eq!(written[i as usize], (front || back).then_some(front));
            }
        }
    }
}

#[cfg(test)]
#[test]
fn queued_hits_in_planes_do_not_cross_the_block() {
    const PLANE: u64 = 2048 * 16;
    let mut end = 65536 + 8192;
    for block in 0..1800u64 {
        for plane in 0..3 {
            let first = 65536 + 8192 + (block * 3 + plane) * PLANE;
            assert_eq!(first, end);
            let last = first + 2047 * 16;
            assert!(last + 16 <= QUEUE_BYTES);
            end = last + 16;
        }
    }
    assert_eq!(end, QUEUE_BYTES);
}

#[cfg(test)]
#[test]
fn queued_hits_fit_the_sun_buffer() {
    for bits in 0..32 {
        let ask = can_queue(bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0, bits & 16 != 0);
        assert_eq!(ask, bits == 1);
    }
    let mut end = 65536 + 8192;
    for group in 0..115200u64 {
        let header = 65536 + ((group >> 6) * 4);
        assert!(header + 4 <= 65536 + 8192);
        let i = (group & 63) << 5;
        let addr = 65536 + 8192 + (((group >> 6) << 11) + i) * 48;
        assert_eq!(addr, end);
        end = addr + 32 * 48;
        assert!(end <= QUEUE_BYTES);
    }
    assert_eq!(end, QUEUE_BYTES);
    assert!(QUEUE_BYTES < u64::from(u32::MAX));
}

pub(super) fn enabled() -> bool {
    static YES: OnceLock<bool> = OnceLock::new();
    *YES.get_or_init(|| std::env::var("POLKA_PT_TRACE").is_ok_and(|v| matches!(v.trim(), "sun,gi" | "sun+gi")))
}

/// The title's cache of light this frame (`POLKA_PT_GI_CACHE=0`: left out): a ray's hit gets what the cache has there beside the sun's light.
fn cache_wanted() -> bool {
    static YES: OnceLock<bool> = OnceLock::new();
    *YES.get_or_init(|| !std::env::var("POLKA_PT_GI_CACHE").is_ok_and(|v| v.trim() == "0"))
}

/// `POLKA_PT_GI_CACHE=2`: a ray that meets nothing brings the cache's light too, in place of the title's own value for the pixel.
fn cache_far() -> bool {
    static YES: OnceLock<bool> = OnceLock::new();
    *YES.get_or_init(|| std::env::var("POLKA_PT_GI_CACHE").is_ok_and(|v| v.trim() == "2"))
}

/// Where the cache lies: its constants, its table of cells and its probes' records (title addresses, with their lengths), and the slot of
/// the picture of how far each probe sees.
#[derive(Clone,Copy)]
struct Cache {
    consts: u64,
    table: (u64, u32),
    records: (u64, u32),
    seen: u32,
}

#[derive(Clone,Copy)]
pub(crate) struct Ticket {
    scene: Scene,
    list: u64,
    lens: u64,
    light: u64,
    records: u64,
    used: u8,
    cache: Option<Cache>,
}

// When there is no tile mask the engine binds its 1x1 RGBA8 placeholder.
// It is not an integer SRV. Leave its slot zero and let the same constants
// as the title's gather decide whether a mask is needed.
fn no_tile_mask(resource: &[u32; 14], desc: &[u32; 16]) -> bool {
    resource[0] == 3 && resource[4..10] == [1, 0, 1, 0x10001, 28, 1]
        && desc[0] == 28 && desc[1] == 4 && desc[4..7] == [0, 1, 0]
}

impl Recorder {
    pub(super) unsafe fn gi_capture(&mut self, scene: Scene) -> Option<Ticket> {
        // SAFETY: still in 191e with its live tables.
        unsafe {
            let (lens, l) = self.bytes_said(Pipe::Compute,1,4)?;
            let (light, b) = self.bytes_said(Pipe::Compute,1,0)?;
            let (records, n) = self.bytes_said(Pipe::Compute,0,8)?;
            if l < 84 || b < 312 || n != 16384*116 { return None; }
            Some(Ticket { scene, list:self.last(), lens, light, records, used:0, cache:None })
        }
    }

    /// In the title's pass that shades by its cache of light: entries 20, 22, 8 and 65 of its first table.
    unsafe fn gi_cache(&mut self) -> Result<Cache,&'static str> {
        // SAFETY: the title's dispatch was just recorded: its tables are live.
        unsafe {
            let (consts, c) = self.bytes_said(Pipe::Compute,0,20).ok_or("GI cache constants")?;
            let (table, t) = self.bytes_said(Pipe::Compute,0,22).ok_or("GI cache table")?;
            let (records, n) = self.bytes_said(Pipe::Compute,0,8).ok_or("GI cache records")?;
            if c < 1844 || t < 4 || n < 56 { return Err("GI cache sizes"); }
            let whole = |bytes: u64| u32::try_from(bytes & !3).map_err(|_| "GI cache too long");
            let i = Pipe::Compute.roots(self.ctx).and_then(|r| r.table_at(0)).ok_or("GI cache tables")?;
            match self.says(Pipe::Compute,0,65) {
                Some(Says::Shader{desc:Some(d),..}) if d[1]==4 => {}
                _ => return Err("GI cache picture"),
            }
            let seen = self.slot_of(1,i,65);
            if seen >= TITLE || seen == 0 { return Err("GI cache transient picture"); }
            Ok(Cache { consts, table:(table,whole(t)?), records:(records,whole(n)?), seen })
        }
    }

    pub(crate) unsafe fn gi_after(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made, args: Option<u64>) {
        let through = match self.hashes()[0] {
            Some(CACHE) => {
                if cache_wanted() && let Some(t) = &mut self.gi_scene {
                    let list = t.list;
                    // SAFETY: as this function's.
                    let found = if list == self.last() { unsafe { self.gi_cache() } } else { Err("GI cache on another list") };
                    match found {
                        Ok(c) => if let Some(t) = &mut self.gi_scene { t.cache = Some(c) },
                        Err(e) => refuse(e),
                    }
                }
                return;
            }
            Some(A) => false,
            Some(B) => true,
            Some(0x34fb_51b8_a031_2e82) => { self.gi_scene = None; return; }
            _ => return,
        };
        let Some(mut t) = self.gi_scene.take() else { return };
        static TRIED: [AtomicU64;2] = [AtomicU64::new(0), AtomicU64::new(0)];
        static DONE: [AtomicU64;2] = [AtomicU64::new(0), AtomicU64::new(0)];
        let lane = usize::from(through);
        let tried = TRIED[lane].fetch_add(1, Relaxed) + 1;
        if tried % 600 == 0 {
            tracing::info!("PT GI through={through} frame={} attempted={tried} before_this={} cache={}",t.scene.frame,DONE[lane].load(Relaxed),t.cache.is_some());
        }
        let bit = if through { 2 } else { 1 };
        if t.used & bit != 0 {
            self.gi_scene = Some(t);
            return;
        }
        // A and B have separate live tables. One unusable gather need not
        // suppress the other. Each still checks the frame, list and builds.
        t.used |= bit;
        if t.used != 3 { self.gi_scene = Some(t); }
        // SAFETY: title dispatch just recorded, same context and live roots.
        match unsafe { self.gi_job(list,made,args,t,through) } {
            Ok(()) => {
                DONE[lane].fetch_add(1, Relaxed);
                static COUNT: AtomicU64 = AtomicU64::new(0);
                let n = COUNT.fetch_add(1, Relaxed);
                if n < 4 || n % 240 == 0 { tracing::info!("PT GI recorded through={through} frame={}",t.scene.frame); }
            }
            Err(e) => refuse(e),
        }
    }

    pub(super) fn gi_raw(&mut self, address:u64, bytes:u32) -> Result<u32,&'static str> {
        let r = self.shared();
        let len = u64::from(bytes);
        if address == 0 || !r.space.backed(address,len) || r.space.room(address)<len { return Err("GI raw range"); }
        let (resource,off) = r.space.place(address).ok_or("GI raw resource")?;
        if off % 16 != 0 { return Err("GI raw alignment"); }
        let slot = self.ring_slots(1);
        r.views.raw(slot,resource,off/4,bytes/4);
        Ok(slot)
    }

    unsafe fn gi_job(&mut self, list:&ID3D12GraphicsCommandList7, made:&Made,
        args:Option<u64>, t:Ticket, through:bool) -> Result<(),&'static str> {
        let r = self.shared();
        let scene = t.scene;
        // [U] goes_on may retarget the title token inside this same native list.
        if scene.frame != r.space.frames() || t.list != self.last()
            || self.open.as_ref().is_none_or(|o| o.list.as_raw()!=list.as_raw())
            || !(rr::on() || rr::cleaning()) || super::super::tryout::on() || budget(0).is_err() { return Err("GI stale or unavailable"); }
        let root = made.signature.as_ref().ok_or("GI signature")?;
        let state = made.state().ok_or("GI state")?;
        let set = &self.sets[1];
        if set.signature != root.as_raw() as usize || self.state != state.as_raw() as usize
            || set.blocks[0] != (0,8) || made.plan.stages.len()!=1 { return Err("GI overridden roots"); }
        let first = set.words[0][6];
        let mut formats = [0u32;2];
        let mut outputs = [0usize;2];
        let stage = &made.plan.stages[0];
        if !stage.halves.is_empty() || !stage.structures.is_empty() || stage.pool.is_some()
            || !stage.root_cbvs.is_empty() || !stage.root_srvs.is_empty() || !stage.root_uavs.is_empty()
            || set.blocks[1].0!=NONE { return Err("GI substituted views"); }
        let tables = || stage.srvs.iter().chain(&stage.uavs).map(|v|v.param)
            .chain(stage.samplers.iter().map(|v|v.param)).chain(made.plan.system);
        let mut expected = 0u64;
        for p in tables().chain(stage.cbvs.iter().map(|v|v.param)).chain(stage.raw_srvs.iter().map(|v|v.param)) {
            if p==0 || p>=64 || expected & (1u64<<p)!=0 { return Err("GI root shape"); }
            expected |= 1u64<<p;
        }
        if set.valid!=expected { return Err("GI missing roots"); }
        let addr = r.space.title_address(args.ok_or("GI not indirect")?);
        let (buf,offset) = r.space.place(addr).ok_or("GI arguments")?;
        if offset%4!=0 || !r.space.backed(addr,12) || r.space.room(addr)<12 { return Err("GI argument range"); }
        let mut slots = [0u32;30];
        slots[18..26].copy_from_slice(&super::mirror::signature(scene.va,scene.builds));
        // SAFETY: read live gather records and use the CBV addresses the title actually bound.
        unsafe {
            let roots = Pipe::Compute.roots(self.ctx).ok_or("GI tables")?;
            for (j,table,entry,size) in [(0,1,18,512u32),(1,0,123,2528)] {
                let v = stage.cbvs.iter().find(|v| v.slot==table && v.entry==entry).ok_or("GI CBV")?;
                if v.param>=64 || self.sets[1].valid & (1u64<<v.param)==0 { return Err("GI CBV unset"); }
                let va = self.sets[1].values[v.param as usize];
                let (a,n) = self.bytes_said(Pipe::Compute,table,entry).ok_or("GI CBV bytes")?;
                if a==0 || n<u64::from(size) || va==0 || va==r.nothing.va || va%256!=0 { return Err("GI CBV range"); }
                slots[j] = self.ring_slots(1);
                r.views.copied(slots[j],va,size);
            }
            let (lens,len) = self.bytes_said(Pipe::Compute,1,3).ok_or("GI lens")?;
            let (exp,n) = self.bytes_said(Pipe::Compute,0,23).ok_or("GI exposure")?;
            if lens!=t.lens || len<84 || n<8 { return Err("GI different view"); }
            slots[3]=self.gi_raw(lens,84)?;
            slots[4]=self.gi_raw(t.light,312)?;
            slots[5]=self.gi_raw(t.records,16384*116)?;
            // (The cache's light needs the exposure's third word. Without it, or if a view of the cache cannot be made, the lane goes on without.)
            let cache = t.cache.filter(|_| n>=12);
            slots[10]=self.gi_raw(exp,if cache.is_some() { 12 } else { 8 })?;
            if let Some(c) = cache {
                let views = self.gi_raw(c.consts,1844)
                    .and_then(|a| Ok((a,self.gi_raw(c.table.0,c.table.1)?,self.gi_raw(c.records.0,c.records.1)?)));
                match views {
                    Ok((a,b,s)) if r.views.texture_shown(c.seen).is_some() => {
                        slots[13..17].copy_from_slice(&[a,b,s,c.seen]);
                        static SAID: AtomicU64 = AtomicU64::new(0);
                        if SAID.fetch_add(1, Relaxed) == 0 { tracing::info!("PT GI: the title's cache of light is read at each hit"); }
                    }
                    Ok(_) => refuse("GI cache picture gone"),
                    Err(e) => refuse(e),
                }
            }
            // Material class of the actual gather. Use its own depth/stencil,
            // with no binding if the layout changed.
            if let (Some(i),Some(Says::Shader{desc:Some(d),..}))=(roots.table_at(0),self.says(Pipe::Compute,0,58)) {
                if d[0]==22 && d[1]==4 && d[4]==0 && d[6]==1 {
                    let slot=self.slot_of(1,i,58);
                    if slot!=0 && slot<TITLE && r.views.texture_shown(slot).is_some_and(|(_,res)|{
                        let info=res.GetDesc();
                        info.Width==2560 && info.Height==1440 && info.SampleDesc.Count==1 && info.DepthOrArraySize==1
                    }) { slots[17]=slot; }
                }
            }
            for (j,table,entry,fmt) in [(2,1,1,42),(6,0,56,62),(7,0,86,21),(8,0,94,41),(9,1,5,28),(11,1,14,0),(12,1,15,42)] {
                let i = roots.table_at(table).ok_or("GI missing table")?;
                let d = match self.says(Pipe::Compute,table,entry) {
                    Some(Says::Shader{desc:Some(d),..}) if j<11 => d,
                    Some(Says::Unordered{desc:Some(d),..}) if j>=11 => d,
                    Some(Says::Placed { unordered: false, resource, desc }) if j == 6 && no_tile_mask(&resource, &desc) => {
                        static ONCE: AtomicBool = AtomicBool::new(false);
                        if !ONCE.swap(true, Relaxed) { tracing::info!("PT GI: optional tile mask absent, using gather flags"); }
                        continue;
                    }
                    other => {
                        static COUNT: AtomicU64 = AtomicU64::new(0);
                        let n = COUNT.fetch_add(1, Relaxed);
                        if n < 2 || n % 240 == 0 {
                            tracing::warn!("PT GI unrecognized view frame={} through={through} table={table} entry={entry} role={j} record={other:?}",scene.frame);
                        }
                        return Err("GI descriptor type");
                    }
                };
                let runs=if j>=11 { &stage.uavs } else { &stage.srvs };
                if !runs.iter().flat_map(|run| &run.views).any(|(_,v)| v.slot==table && v.entry==entry) {
                    return Err("GI missing plan entry");
                }
                let slot = self.slot_of(1,i,entry);
                if slot>=TITLE || slot==0 { return Err("GI transient view"); }
                if j>=11 {
                    formats[j-11]=d[0];
                    if !matches!(d[0],42|26|10|2) { return Err("GI float format"); }
                } else if d[0]!=fmt { return Err("GI view format"); }
                if j==2 {
                    if d[1]!=1 || d[6]<28800 { return Err("GI tile list"); }
                } else {
                    if d[1]!=4 || d[if j>=11 {2} else {4}]!=0 { return Err("GI mip"); }
                    let (_,res)=r.views.texture_shown(slot).ok_or("GI unresolved texture")?;
                    if j>=11 { outputs[j-11]=res.as_raw() as usize; }
                    let desc=res.GetDesc();
                    let size=if j==6 {(160,90)} else {(2560,1440)};
                    if (desc.Width,desc.Height)!=size || desc.SampleDesc.Count!=1 || desc.DepthOrArraySize!=1 {
                        return Err("GI extent");
                    }
                }
                slots[j]=slot;
            }
        }
        if outputs[0]!=outputs[1] { return Err("GI unexpected diffuse aliases"); }
        let gpu=GPU.get().and_then(|v| v.as_ref().ok()).ok_or("GI sun GPU")?;
        if gpu.device.as_raw()!=r.device.as_raw() { return Err("GI device"); }
        // GI_LANE uses the hit's checked picture and never reads t7.
        if r.nothing.va==0 { return Err("GI fallback buffer absent"); }
        let four_rows = r.programs.pipelines.gather_rows();
        let selected = gpu.queue.as_ref().filter(|_| queue_fits(queue_mode(), four_rows));
        if gpu.queue.is_some() && selected.is_none() {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("PT GI: packets require four rows, keeping the ordinary gather"));
        }
        let pso = if let Some(queue) = selected {
            &queue.clear
        } else {
            PSO.get_or_init(|| {
                let mode = std::env::var("POLKA_PT_GI_SINGLE").unwrap_or_default();
                let check = std::env::var("POLKA_PT_GI_CHECK").is_ok_and(|v| v.trim() == "1");
                let local = local_program(&mode, four_rows, reuse(), cache_far(), viewing(), check);
                if mode.trim().starts_with("local") && local.is_none() {
                    tracing::warn!("PT GI: {mode} requires four rows, one frame and no preview, checks or far cache, keeping the general program");
                }
                if let Some(code) = local.or_else(|| single_program(&mode, reuse(), cache_far())) {
                    match raw::pipeline(&r.device, &gpu.root, code) {
                        Ok(program) => {
                            tracing::info!("PT GI: single-frame program with shared table slots, mode={mode}");
                            return Ok(program);
                        }
                        Err(why) => tracing::warn!("PT GI: single-frame program {mode} refused: {why}, keeping the general program"),
                    }
                }
                raw::pipeline(&r.device, &gpu.root, GI).inspect_err(|e| tracing::warn!("GI PSO {e}"))
            }).as_ref().map_err(|_| "GI PSO")?
        };
        for (a,b) in scene.va.into_iter().zip(scene.builds) {
            if r.rays.at(a).and_then(|v|v.1)!=Some(b) { return Err("GI changed TLAS"); }
            r.rays.traced(a).map_err(|_| "GI retired TLAS")?;
        }
        let mut flags = u32::from(super::mirror::on()) | (u32::from(super::mirror::debug()!=0)<<1)
            | (u32::from(character_light())<<2)
            | (u32::from(four_rows)<<4);
        if reuse() && !viewing() {
            let eye = rr::eye_for_light(scene.frame);
            if let Some(pos) = eye {
                slots[26..29].copy_from_slice(&pos.map(f32::to_bits));
                flags |= 8;
            }
            static EYES:AtomicU64=AtomicU64::new(0);
            static TESTED:AtomicU64=AtomicU64::new(0);
            if eye.is_some() { EYES.fetch_add(1,Relaxed); }
            let n=TESTED.fetch_add(1,Relaxed)+1;
            if n==1 || n%600==0 {
                tracing::info!("PT history: {} of {n} current eyes, last={eye:?} stencil={} formats={formats:?}",EYES.load(Relaxed),slots[17]!=0);
            }
        }
        let (at,to)=self.room((slots.len()*4) as u64,16);
        let words=[u32::try_from(at).map_err(|_| "GI table range")?,scene.frame as u32,u32::from(through),first,formats[0],formats[1],if cache_far() { 2 } else { 0 },
            flags];
        // SAFETY: same list, same heaps. All checks precede the first private bind.
        unsafe {
            std::ptr::copy_nonoverlapping(slots.as_ptr(),to,slots.len());
            self.mark(0x4749_0001 + u64::from(through), || if through { "PT bounce B".into() } else { "PT bounce A".into() });
            rays::barrier(list);
            list.SetComputeRootSignature(&gpu.root);
            list.SetPipelineState(pso);
            list.SetComputeRoot32BitConstants(0,8,words.as_ptr().cast(),0);
            list.SetComputeRootDescriptorTable(1,r.views.card(SYSTEM));
            list.SetComputeRootShaderResourceView(2,scene.va[0]);
            list.SetComputeRootShaderResourceView(3,scene.va[1]);
            list.SetComputeRootUnorderedAccessView(4,gpu.buffer.GetGPUVirtualAddress());
            list.SetComputeRoot32BitConstant(5,u32::from(std::env::var("POLKA_PT_GI_CHECK").is_ok_and(|v| v.trim() == "1")),0);
            list.SetComputeRoot32BitConstant(5,near_radius(),1);
            list.SetComputeRootShaderResourceView(6,r.nothing.va);
            if let Some(queue) = selected {
                // The trace keeps the gather's indirect arguments. The light pass uses
                // a fixed grid with a count per row. No ray count or order is
                // passed through CPU memory. Each barrier covers all preceding UAV writes.
                list.Dispatch(29,1,1);
                rays::barrier(list);
                list.SetPipelineState(&queue.trace);
                list.ExecuteIndirect(&r.signatures[2],1,buf,offset,None,0);
                rays::barrier(list);
                self.mark(0x4749_0003 + u64::from(through), || if through { "PT light B".into() } else { "PT light A".into() });
                list.SetPipelineState(&queue.shade);
                list.Dispatch(queue.columns,1800,1);
            } else {
                list.ExecuteIndirect(&r.signatures[2],1,buf,offset,None,0);
            }
            rays::barrier(list);
            list.SetComputeRootSignature(root);
            list.SetPipelineState(state);
            let prior=&self.sets[1];
            list.SetComputeRoot32BitConstants(0,8,prior.words[0].as_ptr().cast(),0);
            for p in tables() {
                list.SetComputeRootDescriptorTable(p,D3D12_GPU_DESCRIPTOR_HANDLE { ptr: prior.values[p as usize] });
            }
            for v in &stage.cbvs {
                list.SetComputeRootConstantBufferView(v.param,prior.values[v.param as usize]);
            }
            for v in &stage.raw_srvs {
                list.SetComputeRootShaderResourceView(v.param,prior.values[v.param as usize]);
            }
        }
        Ok(())
    }
}

fn character_light() -> bool {
    static ENABLED:OnceLock<bool>=OnceLock::new();
    *ENABLED.get_or_init(||std::env::var("POLKA_PT_PEOPLE").is_ok_and(|v|v=="1"))
}

pub(super) fn reuse() -> bool {
    static ENABLED:OnceLock<bool>=OnceLock::new();
    *ENABLED.get_or_init(||std::env::var("POLKA_PT_REUSE").is_ok_and(|v|v=="1"))
}
