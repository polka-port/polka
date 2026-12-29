//! Our own cleaner for traced reflections: a ray for each point, without Ray Reconstruction and without the engine's filters.
//!
//! Raw reflections are sharp because every point has a ray of its own and nothing smooths them; alone they are grain. Ray Reconstruction takes
//! the grain out for about 6 ms of the card's time, the engine's own filters for less, but blurred. This takes it out right behind the engine's
//! resolve, where [`super::energy`] has made each sample as bright as the engine makes it (`shaders/rr_clean.hlsl`): each point's sample goes
//! together with what the pictures before made of it, found by the camera of the picture before, and with a few neighbours of the same surface.
//!
//! `POLKA_OWN_CLEANER=1`, counted at the start; not while Ray Reconstruction makes the pictures. `POLKA_CLEANER_SHOW`: 1 how many pictures a
//! point has, 2 how rough it is, 3 how far its ray went. `POLKA_CLEANER_MOST`: how many pictures go together at most (32).
use super::*;

/// The two programs, for the surfaces and for glass.
const GATHER: [&[u8]; 2] = [include_bytes!("../../../shaders/rr_clean_gather.dxil"), include_bytes!("../../../shaders/rr_clean_gather_glass.dxil")];
const SPREAD: [&[u8]; 2] = [include_bytes!("../../../shaders/rr_clean_spread.dxil"), include_bytes!("../../../shaders/rr_clean_spread_glass.dxil")];
const WORDS: usize = 24;
const BEFORE: u32 = 1;
const FAR_THERE: u32 = 2;
const PAST: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;
const Z: DXGI_FORMAT = DXGI_FORMAT_R32_FLOAT;

/// The player asked for it.
pub(in crate::render) fn asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| std::env::var("POLKA_OWN_CLEANER").is_ok_and(|v| v.trim() == "1"))
}

/// It is to clean: asked for, the reflections are raw, and Ray Reconstruction does not make the pictures.
pub(in crate::render) fn on() -> bool {
    asked() && RAW.load(Relaxed) && !super::on()
}

fn number(variable: &str, default: u32) -> u32 {
    std::env::var(variable).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

/// What stays from picture to picture.
struct Kept {
    used: Instant,
    size: [u32; 2],
    /// What the pictures before made, and how far each point was: the last one's at `at`.
    past: [ID3D12Resource; 2],
    z: [ID3D12Resource; 2],
    at: usize,
    turn: u32,
    /// The frame and the camera of the last one.
    last: Option<(u64, View)>,
    gather: Pass,
    spread: Pass,
}

// SAFETY: D3D12's objects are free-threaded.
unsafe impl Send for Kept {}

/// The newest size is last. Keep older sizes only while recorded lists can
/// reference them. Each surface owns a separate history.
static KEPT: [Mutex<Vec<Kept>>; 2] = [Mutex::new(Vec::new()), Mutex::new(Vec::new())];

fn release(history: &mut Vec<Kept>, before: Instant, active: bool) {
    let mut left = history.len();
    history.retain(|k| {
        left -= 1;
        k.used > before || (active && left == 0)
    });
}

/// The card is through with lists begun at or before this time.
pub(super) fn retire(before: Instant) {
    for slot in &KEPT {
        let mut sizes = held(slot);
        let kept = sizes.len();
        release(&mut sizes, before, on());
        if kept != sizes.len() {
            tracing::info!("cleaner: released {} old histories", kept - sizes.len());
        }
    }
}

#[test]
fn only_the_active_size_and_unfinished_lists_keep_their_cleaner_textures() {
    let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
    let mut history = Vec::new();
    for w in [16, 32, 64] {
        history.push(Kept::new(&gpu.device, [w, 16], false).expect("a history"));
    }
    let start = Instant::now();
    for (i, k) in history.iter_mut().enumerate() {
        k.used = start + Duration::from_secs(i as u64);
    }
    release(&mut history, start, false);
    assert_eq!(history.len(), 2);
    let end = start + Duration::from_secs(2);
    release(&mut history, end, true);
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].size, [64, 16]);
    release(&mut history, end, false);
    assert!(history.is_empty());
    assert!(gpu.complaints().is_empty());
}

impl Kept {
    fn new(device: &ID3D12Device, size: [u32; 2], glass: bool) -> Result<Kept, String> {
        let make = |format| texture(device, size, format);
        Ok(Kept {
            used: Instant::now(),
            size,
            past: [make(PAST)?, make(PAST)?],
            z: [make(Z)?, make(Z)?],
            at: 0,
            turn: 0,
            last: None,
            gather: Pass::new(device, GATHER[usize::from(glass)], WORDS as u32, 7, 2)?,
            spread: Pass::new(device, SPREAD[usize::from(glass)], WORDS as u32, 5, 1)?,
        })
    }
}

/// What the programs read and write.
pub(super) struct Clean<'a> {
    pub(super) lit: &'a Tex,
    pub(super) rays: &'a Tex,
    /// The surfaces' material with the format it is seen in and how that view puts its four numbers, and the picture's depth; or the layer
    /// of glass the rays began at.
    pub(super) surface: Surface<'a>,
    /// How far the rays went, if the engine says it for each point.
    pub(super) far: Option<&'a Tex>,
    pub(super) view: View,
    pub(super) frame: u64,
}

pub(super) enum Surface<'a> {
    Solid { material: (&'a Tex, u32, u32), depth: &'a Tex },
    Glass { layer: &'a Tex },
}

/// The camera of the reflections' rays of this frame for a picture so large, and how far they went.
pub(super) fn told(of: [u32; 2], now: u64) -> (Option<View>, Option<Arc<Tex>>) {
    let told = held(&TOLD);
    let camera = told.cameras.iter().rev().find(|c| c.size == of && now.abs_diff(c.frame) <= 1);
    let view = camera.map(|c| c.view);
    // (How far the rays went is that camera's own: of the same depth and the same frame, not just as large and a few frames old.)
    let far = camera
        .and_then(|c| told.mirrored.iter().rev().find(|m| m.size == of && m.depth == c.depth && m.frame.abs_diff(c.frame) <= 1))
        .and_then(|m| m.textures[0].upgrade());
    (view, far.filter(|far| size(far) == of && far.view_format(34, false, 0) == Some(34)))
}

/// Records it; all textures are at home, before and after.
pub(super) fn record(renderer: &Renderer, list: &ID3D12GraphicsCommandList7, c: &Clean) -> Result<(), String> {
    let of = size(c.lit);
    let glass = matches!(c.surface, Surface::Glass { .. });
    let device = &renderer.device;
    let mut kept = held(&KEPT[usize::from(glass)]);
    if kept.last().is_none_or(|k| k.size != of) {
        // A rapid succession of sizes need not wait for periodic retirement.
        let next = Kept::new(device, of, glass)?;
        kept.retain(|k| !renderer.lists.through(k.used));
        kept.push(next);
    }
    let k = kept.last_mut().ok_or("nothing is kept")?;
    k.used = Instant::now();
    let format = |t: &Tex, asked: u32| t.view_format(asked, false, 0).map(|f| DXGI_FORMAT(f as i32)).ok_or("a texture cannot be read");
    let (surface, depth, mapping) = match c.surface {
        Surface::Solid { material, depth } => ((&material.0.resource, format(material.0, material.1)?), Some((&depth.resource, format(depth, 0)?)), material.2),
        Surface::Glass { layer } => ((&layer.resource, DXGI_FORMAT_R32G32_UINT), None, 0),
    };
    let far = c.far.map(|far| (&far.resource, DXGI_FORMAT_R16G16_FLOAT));
    // (One of this frame again, another view of the engine's, is no past.)
    let before = k.last.filter(|(frame, _)| (1..=2).contains(&c.frame.wrapping_sub(*frame))).map(|(_, view)| view);

    static SHOWN: OnceLock<[u32; 2]> = OnceLock::new();
    let [shown, most] = *SHOWN.get_or_init(|| [number("POLKA_CLEANER_SHOW", 0).min(3), number("POLKA_CLEANER_MOST", 32).clamp(1, 255)]);
    let mut w = [0u32; WORDS];
    let p = &c.view.projection;
    w[..6].copy_from_slice(&[of[0], of[1], p[0][0].to_bits(), p[1][1].to_bits(), p[3][2].to_bits(), p[2][2].to_bits()]);
    w[8] = shown << 8 | if far.is_some() { FAR_THERE } else { 0 };
    w[9] = mapping;
    w[10] = (most as f32).to_bits();
    w[11] = k.turn;
    if let Some(before) = &before {
        w[6..8].copy_from_slice(&[before.projection[0][0], before.projection[1][1]].map(f32::to_bits));
        w[8] |= BEFORE;
        for (row, to) in relative(&c.view, before).iter().zip(w[12..].chunks_exact_mut(4)) {
            to.copy_from_slice(&row.map(f32::to_bits));
        }
    }

    let (old, new) = (k.at, 1 - k.at);
    let groups = of.map(|s| s.div_ceil(8));
    let reads = [
        Some((&c.lit.resource, DXGI_FORMAT_R32_UINT)),
        Some((&c.rays.resource, format(c.rays, 42)?)),
        Some(surface),
        depth,
        far,
        Some((&k.past[old], PAST)),
        Some((&k.z[old], Z)),
    ];
    let (mark, name) = if glass { (21, "cleaner glass gather") } else { (20, "cleaner solid gather") };
    crate::render::clock::part(list, mark, name);
    // Spread reads the unblurred gather result. That is also the next frame's
    // history. Keep it in the other slot, with its matching depth.
    turn(list, &k.past[new], Is::Home, Is::Written);
    turn(list, &k.z[new], Is::Home, Is::Written);
    k.gather.run(device, list, &w, &reads, &[(&k.past[new], PAST), (&k.z[new], Z)], groups);
    turn(list, &k.past[new], Is::Written, Is::Home);
    turn(list, &k.z[new], Is::Written, Is::Home);

    let reads = [Some((&k.past[new], PAST)), Some((&k.z[new], Z)), Some(surface), depth, far];
    let (mark, name) = if glass { (23, "cleaner glass spread") } else { (22, "cleaner solid spread") };
    crate::render::clock::part(list, mark, name);
    turn(list, &c.lit.resource, Is::Home, Is::Written);
    k.spread.run(device, list, &w, &reads, &[(&c.lit.resource, DXGI_FORMAT_R32_UINT)], groups);
    turn(list, &c.lit.resource, Is::Written, Is::Home);

    crate::render::clock::part(list, crate::render::clock::ASIDE, "beside the engine");
    k.at = new;
    k.turn = k.turn.wrapping_add(1);
    k.last = Some((c.frame, c.view));
    Ok(())
}

static SAID: Mutex<Option<String>> = Mutex::new(None);

/// Each reason once, and again when it works after it did not.
pub(super) fn failed(why: &str) {
    let mut said = held(&SAID);
    if said.as_deref() != Some(why) {
        tracing::warn!("reflections: our own cleaner did not run, they are raw: {why}");
        *said = Some(why.to_owned());
    }
}

pub(super) fn works() {
    let mut said = held(&SAID);
    if said.as_deref() != Some("") {
        tracing::info!("reflections: a ray for each point, cleaned by our own cleaner (no Ray Reconstruction, none of the engine's filters)");
        *said = Some(String::new());
    }
}
