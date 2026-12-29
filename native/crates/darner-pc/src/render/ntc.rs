//! Optional staged RTXNTC import. The SDK decodes before launch. Only immutable
//! BC blocks enter this path. Neither file access nor inference runs at upload.
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;

use super::files_tiles::{self as tiles, Read, Rows};

const LIMIT: u64 = 256 << 20;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Shape(u32, u32, u32);

impl Shape {
    fn row(self) -> Option<usize> {
        let bytes = match self.2 {
            71 | 72 | 80 => 8,
            74 | 75 | 77 | 78 | 83 | 98 | 99 => 16,
            _ => return None,
        };
        (self.0 > 0 && self.1 > 0 && self.0 <= 16384 && self.1 <= 16384).then(|| self.0.div_ceil(4) as usize * bytes)
    }
}

fn parse(data: &[u8]) -> Option<Shape> {
    if data.len() < 148 || &data[..4] != b"DDS " || &data[84..88] != b"DX10" {
        return None;
    }
    let word = |i: usize| u32::from_le_bytes(data[i..i + 4].try_into().expect("in header"));
    let shape = Shape(word(16), word(12), word(128));
    (word(4) == 124
        && word(76) == 32
        && word(80) & 4 != 0
        && word(24) <= 1
        && word(28) == 1
        && word(132) == 3
        && word(136) == 0
        && word(140) == 1
        && data.len() == 148 + shape.row()? * shape.1.div_ceil(4) as usize)
        .then_some(shape)
}

fn source_key(read: &Read<'_>, level: u32, slice: u32, shape: Shape) -> Option<blake3::Hash> {
    let mip = level.checked_sub(read.shift)?;
    let l = read.image;
    let format = shape.2;
    let (begin, end) = tiles::place(l, mip, slice);
    if begin < read.offset || end <= begin {
        return None;
    }
    let Some(src) = read.bytes.get((begin - read.offset) as usize..(end - read.offset) as usize) else {
        return None;
    };
    let mut h = blake3::Hasher::new();
    h.update(b"polka-ntc-v1");
    for word in [
        shape.0,
        shape.1,
        format,
        level,
        l.desc.width,
        l.desc.height,
        l.desc.mips,
        l.mips[mip as usize].pitch,
    ] {
        h.update(&word.to_le_bytes());
    }
    Some(h.update(src).finalize())
}

/// A diagnostic tag follows a single texture allocation, never a reusable
/// descriptor slot. A partial or conflicting finest level cannot identify it.
pub(super) struct Identity {
    key: std::sync::OnceLock<blake3::Hash>,
    changed: std::sync::atomic::AtomicBool,
}

pub(super) fn observing() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("POLKA_NTC_BINDINGS").is_ok_and(|v| v == "1"))
}

impl Identity {
    pub(super) fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            key: std::sync::OnceLock::new(),
            changed: std::sync::atomic::AtomicBool::new(false),
        })
    }

    pub(super) fn note(&self, read: &Read<'_>, format: u32) {
        let l = read.image;
        let shape = Shape(l.desc.width, l.desc.height, format);
        if read.shift != 0 || l.desc.dimension != darner_formats::texture::Dimension::Tex2d ||
            l.slices != 1 || shape.row().is_none() || l.desc.width < 128 || l.desc.height < 128 {
            self.changed.store(true, std::sync::atomic::Ordering::Release);
            return;
        }
        let key = source_key(read, 0, 0, shape);
        if key.is_none_or(|v| self.key.get_or_init(|| v) != &v) {
            self.changed.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    pub(super) fn get(&self) -> Option<blake3::Hash> {
        let key = *self.key.get()?;
        (!self.changed.load(std::sync::atomic::Ordering::Acquire)).then_some(key)
    }
}

#[derive(Default)]
pub(super) struct Staged {
    shapes: HashSet<Shape>,
    entries: HashMap<blake3::Hash, (Shape, Vec<u8>)>,
    scan: Option<Mutex<HashSet<blake3::Hash>>>,
}

impl Staged {
    pub(super) fn configured() -> Option<Self> {
        if std::env::var("POLKA_NTC_SCAN").is_ok_and(|s| s == "1") {
            return Some(Self {
                scan: Some(Mutex::default()),
                ..Self::default()
            });
        }
        let dir = std::env::var_os("POLKA_NTC_DIR")?;
        match Self::load(Path::new(&dir)) {
            Ok(s) => {
                tracing::info!("RTXNTC: {} staged levels", s.entries.len());
                Some(s)
            }
            Err(e) => {
                tracing::warn!("RTXNTC: keeping original textures: {e}");
                None
            }
        }
    }

    fn load(dir: &Path) -> Result<Self, String> {
        use std::io::Read as _;
        let mut out = Self::default();
        let mut left = LIMIT;
        for entry in dir.read_dir().map_err(|e| format!("{}: {e}", dir.display()))? {
            let p = entry.map_err(|e| e.to_string())?.path();
            if p.extension().is_none_or(|e| e != "dds") {
                continue;
            }
            let why = |e| format!("{}: {e}", p.display());
            let hash = p
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| blake3::Hash::from_hex(s).ok())
                .ok_or_else(|| format!("bad staged name {}", p.display()))?;
            let mut data = Vec::new();
            std::fs::File::open(&p).map_err(why)?.take(left + 1).read_to_end(&mut data).map_err(why)?;
            left = left.checked_sub(data.len() as u64).ok_or("256 MiB staging limit exceeded")?;
            let shape = parse(&data).ok_or_else(|| format!("invalid single-level BC texture {}", p.display()))?;
            out.shapes.insert(shape);
            if out.entries.insert(hash, (shape, data)).is_some() {
                return Err("duplicate mip key".into());
            }
        }
        if out.entries.is_empty() {
            return Err("no staged levels".into());
        }
        Ok(out)
    }

    pub(super) fn apply(&self, read: &Read<'_>, level: u32, slice: u32, format: u32, rows: &Rows, dst: &mut [u8]) -> bool {
        let l = read.image;
        if l.desc.dimension != darner_formats::texture::Dimension::Tex2d || l.slices != 1 || slice != 0 || rows.depth != 1 {
            return false;
        }
        let mip = level - read.shift;
        let shape = Shape((l.desc.width >> mip).max(1), (l.desc.height >> mip).max(1), format);
        if self.scan.is_none() && !self.shapes.contains(&shape) {
            return false;
        }
        if shape.row() != Some(rows.row as usize) || shape.1.div_ceil(4) != rows.rows {
            return false;
        }
        let Some(hash) = source_key(read, level, slice, shape) else { return false };
        if let Some(scan) = &self.scan {
            let mut seen = scan.lock().unwrap_or_else(|e| e.into_inner());
            if seen.len() < 400_000 && seen.insert(hash) {
                tracing::info!("RTXNTC: source {} {}x{} dxgi={} level={} of {}x{} with {} levels", hash, shape.0, shape.1, format, level, l.desc.width, l.desc.height, l.desc.mips);
            }
            return false;
        }
        if let Some((expected, data)) = self.entries.get(&hash)
            && *expected == shape
            && rows.pitch >= rows.row
            && dst.len() == rows.bytes() as usize
        {
            for (to, from) in dst.chunks_exact_mut(rows.pitch as usize).zip(data[148..].chunks_exact(rows.row as usize)) {
                to[..from.len()].copy_from_slice(from);
            }
            return true;
        }
        false
    }
}


// Inspect read-only hit-record inputs while they still belong to the shadow
// dispatch. Record counts do not establish pixel frequency, shared UVs,
// LOD or sampler equivalence.
pub(super) unsafe fn observe(r: &super::recorder::Renderer, records: u64, bytes: u64) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static SEEN: AtomicU64 = AtomicU64::new(0);
    let n = SEEN.fetch_add(1, Relaxed);
    if n % 240 != 0 || n >= 240 * 48 { return; }
    const COUNT: usize = 16384;
    const BYTES: u64 = (116 * COUNT) as u64;
    if records == 0 || bytes != BYTES || !r.space.backed(records, BYTES) || r.space.room(records) < BYTES {
        tracing::warn!("RTXNTC: no complete live ray table for binding survey");
        return;
    }
    let mut words = vec![[0u32; 29]; COUNT];
    // SAFETY: Valid for this pass, allocation above holds COUNT full records.
    if !unsafe { r.space.read(records, words.as_mut_ptr().cast(), BYTES) } {
        tracing::warn!("RTXNTC: cannot read live ray table");
        return;
    }
    let mut slots = HashMap::new();
    let mut count = HashMap::new();
    let mut tagged = 0usize;
    let mut lookup = |word: u32| {
        let slot = word & 0x07ff_ffff;
        if slot <= 0x200 || slot >= super::views::TITLE { return None; }
        *slots.entry(slot).or_insert_with(|| r.views.ntc_picture(slot))
    };
    // Record 13 is the texture read directly in met() and surface().
    // An indirect table offset in word 16 is not proof of another binding.
    // Never chase that word into unverified CPU memory.
    for row in &words {
        if row[16] == 0 { continue; }
        let Some((own, fmt)) = lookup(row[13]) else { continue };
        tagged += 1;
        *count.entry((own.to_string(),fmt)).or_insert(0u32) += 1;
    }
    tracing::info!("RTXNTC: ray survey {} frame={} slots={} tagged={tagged} combinations={}", n/240,
        r.space.frames(), slots.len(), count.len());
    let mut sorted: Vec<_> = count.into_iter().collect();
    sorted.sort_unstable_by(|(a,x),(b,y)| y.cmp(x).then(a.cmp(b)));
    for ((own,fmt), amount) in sorted {
        tracing::info!("RTXNTC: ray material {own} view={fmt} records={amount}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiles::tests::{described, painted};

    fn dds() -> Vec<u8> {
        let mut buf = vec![0u8; 148 + 16 * 4];
        buf[..4].copy_from_slice(b"DDS ");
        buf[84..88].copy_from_slice(b"DX10");
        for (at, v) in [(4, 124u32), (12, 8), (16, 8), (28, 1), (76, 32), (80, 4), (128, 98), (132, 3), (140, 1)] {
            buf[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        buf[148..].fill(42);
        buf
    }

    #[test]
    fn binding_follows_one_full_top_level() {
        let l = tiles::layout(&described(3, 256, 256, 1, 3, 98)).expect("test layout");
        let (bytes, _) = painted(&l, 4);
        let read = Read { bytes: &bytes, image: &l, shift: 0, offset: 0 };
        let seen = Identity::new();
        assert_eq!(seen.get(), None);
        seen.note(&read, 98);
        let expected = source_key(&read, 0, 0, Shape(256, 256, 98)).expect("whole top level");
        assert_eq!(seen.get(), Some(expected));
        seen.note(&read, 98);
        assert_eq!(seen.get(), Some(expected));
        let (other, _) = painted(&l, 5);
        seen.note(&Read { bytes: &other, ..read }, 98);
        assert_eq!(seen.get(), None);
        seen.note(&read, 98);
        assert_eq!(seen.get(), None);
        let short = Identity::new();
        short.note(&Read { bytes: &bytes[..8], ..read }, 98);
        assert_eq!(short.get(), None);
    }

    #[test]
    fn rejects_truncated_or_incompatible_dds() {
        let mut data = dds();
        assert_eq!(parse(&data), Some(Shape(8, 8, 98)));
        for n in 0..data.len() {
            assert!(parse(&data[..n]).is_none());
        }
        for i in [0, 4, 12, 16, 28, 76, 80, 84, 128, 132, 136, 140] {
            let mut bad = data.clone();
            bad[i] ^= 0x84;
            assert_eq!(parse(&bad), None, "at {i}");
        }
        data.push(0);
        assert!(parse(&data).is_none());
    }

    fn exercise(data: Vec<u8>) {
        let shape = parse(&data).unwrap();
        let l = tiles::layout(&described(3, shape.0, shape.1, 1, 1, shape.2)).unwrap();
        let (bytes, _) = painted(&l, 4);
        let read = Read {
            bytes: &bytes,
            image: &l,
            shift: 0,
            offset: 0,
        };
        let rows = [(0, Rows::of(&l, 0, 256))];
        let pieces = [(0, 0)];
        let mut original = vec![7; rows[0].1.bytes() as usize];
        assert_eq!(read.lay(&pieces, &rows, &mut original), [true]);
        let mut ntc = Staged {
            scan: Some(Mutex::default()),
            ..Staged::default()
        };
        let mut actual = vec![7; original.len()];
        assert_eq!(read.lay_staged(&pieces, &rows, &mut actual, Some((&ntc, shape.2))), [true]);
        assert_eq!(actual, original);
        let key = *ntc.scan.take().unwrap().into_inner().unwrap().iter().next().unwrap();
        ntc.shapes.insert(shape);
        ntc.entries.insert(key, (shape, data.clone()));
        actual.fill(7);
        assert_eq!(read.lay_staged(&pieces, &rows, &mut actual, Some((&ntc, shape.2))), [true]);
        let row = shape.row().unwrap();
        for (a, b) in actual.chunks_exact(rows[0].1.pitch as usize).zip(data[148..].chunks_exact(row)) {
            assert_eq!(&a[..row], b);
            assert!(a[row..].iter().all(|&v| v == 7));
        }
        let mut other = bytes.clone();
        other[0] ^= 1;
        let missing = Read { bytes: &other, ..read };
        assert!(!ntc.apply(&missing, 0, 0, shape.2, &rows[0].1, &mut actual));
        assert!(!ntc.apply(&read, 0, 0, 71, &rows[0].1, &mut actual));
    }

    #[test]
    fn staged_level_preserves_padding_and_falls_back() {
        exercise(dds());
    }

    #[test]
    #[ignore = "needs an SDK staging directory in POLKA_NTC_TEST_DIR"]
    fn sdk_staging() {
        let dir = std::env::var_os("POLKA_NTC_TEST_DIR").expect("supply a staged SDK material");
        let staged = Staged::load(Path::new(&dir)).unwrap();
        for (_, data) in staged.entries.into_values() {
            exercise(data);
        }
    }
}
