//! `native.pack`: the finished PC programs of the whole game in one file.
//!
//! The file, all numbers little endian: `HUSTLER2`, the number of programs (u32), nought (u32); for each program 56 bytes, by rising key:
//! hash (u64), stage (u8, the order of [`Stage`]), form (u8), nought (u16), length of the code (u32), place in the file (u64), 24 bytes
//! that mark what it was made from, length of the binding data (u32), nought (u32); then for each its binding data and its code, a DXIL
//! container.
//!
//! It is mapped, not read: 800 MB of which a place of the game needs a few dozen, and the driver takes the code from where it lies.
//! A program's binding data is read when it is first asked for and kept.
//!
//! Of the forms two are of use here. [`USUAL`] is the program as it is. [`JOINED`] is one half of a pair of a mesh and a pixel program
//! whose values between them would not fit a mesh program's output if the mesh program handed on all it can: there the usual mesh program
//! hands on its positions alone (what the depth passes want), and the joined one the values the pixel program reads. A joined program
//! reads the same bindings as its usual form, so the file has none beside it. [`super::joined`] says which are whose.
use std::cmp::Ordering;
use std::fs::File;
use std::ops::Deref;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READONLY, PrefetchVirtualMemory, UnmapViewOfFile,
    WIN32_MEMORY_RANGE_ENTRY,
};
use windows::Win32::System::Threading::GetCurrentProcess;

use super::bindings::Bindings;
use super::desc::Stage;

const TAG: &[u8; 8] = b"HUSTLER2";
const HEAD: usize = 16;
const ENTRY: usize = 56;
const STAGES: [Stage; 5] = [Stage::Quad, Stage::Vertex, Stage::Pixel, Stage::Compute, Stage::Mesh];

/// A program as it is.
const USUAL: u8 = 0;
/// One half of a mesh and pixel pair joined with each other.
const JOINED: u8 = 2;
/// A pair built together from both original programs. Its two hashes are stored ahead of each code.
const PAIRED: u8 = 3;

/// The file in memory, for as long as anything of it is in use.
struct Map {
    at: *const u8,
    len: usize,
}
// SAFETY: a read-only view of a file, unmapped by the last owner.
unsafe impl Send for Map {}
// SAFETY: as above, nobody writes it.
unsafe impl Sync for Map {}

impl Map {
    fn of(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let len = file.metadata().map_err(|e| format!("{}: {e}", path.display()))?.len();
        // (An empty file cannot be mapped.)
        if len < HEAD as u64 {
            return Err(format!("{}: {len} bytes are no pack of programs", path.display()));
        }
        // SAFETY: a read-only mapping of the whole open file. The view keeps the mapping and the file alive by itself, so both handles
        // may go. Opened as `File` opens it, others may still replace the file by renaming another over it, but not shorten it while it
        // is mapped.
        let at = unsafe {
            let mapping = CreateFileMappingW(HANDLE(file.as_raw_handle()), None, PAGE_READONLY, 0, 0, None).map_err(|e| format!("{}: {e}", path.display()))?;
            let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
            let why = windows::core::Error::from_thread();
            let _ = CloseHandle(mapping);
            if view.Value.is_null() {
                return Err(format!("{}: {why}", path.display()));
            }
            view.Value
        };
        Ok(Self { at: at.cast::<u8>(), len: len as usize })
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the view is `len` bytes and lives as long as this.
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        // SAFETY: the view made in `of`, unmapped once.
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.at.cast_mut().cast() });
        }
    }
}

struct Entry {
    hash: u64,
    stage: Stage,
    form: u8,
    at: usize,
    bindings: usize,
    code: usize,
    read: OnceLock<Result<Arc<Bindings>, String>>,
}

impl Entry {
    fn key(&self) -> (u64, Stage, u8) {
        (self.hash, self.stage, self.form)
    }
}

// One writer of dispatch arguments, two readers. Compare actual DXIL
// rather than the title's hashes alone. A translated fallback or a
// different edition might give the same hash a different layout.
struct Gather {
    key: u64,
    original: &'static [u8],
    rows: &'static [u8],
}

macro_rules! gather {
    ($key:expr, $file:literal) => {
        Gather {
            key: $key,
            original: include_bytes!(concat!(env!("OUT_DIR"), "/", $file, ".original.dxil")),
            rows: include_bytes!(concat!(env!("OUT_DIR"), "/", $file, ".rows.dxil")),
        }
    };
}

static GATHER: [Gather; 3] = [
    gather!(0xbad0_1f53_f532_48e5, "bad01f53f53248e5"),
    gather!(0x2dc3_64df_5d32_78b8, "2dc364df5d3278b8"),
    gather!(0x940c_2635_dc13_12f4, "940c2635dc1312f4"),
];

#[derive(Clone)]
enum Bytes {
    File(usize, usize),
    Gather(&'static [u8]),
}

/// The code of a program. Keep its originating map for pair checks.
#[derive(Clone)]
pub struct Code {
    map: Arc<Map>,
    bytes: Bytes,
}

impl Deref for Code {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self.bytes {
            Bytes::File(at, len) => &self.map.bytes()[at..at + len],
            Bytes::Gather(code) => code,
        }
    }
}

/// A finished program.
#[derive(Clone)]
pub struct Program {
    pub code: Code,
    pub bindings: Arc<Bindings>,
}

pub struct Pack {
    map: Arc<Map>,
    /// The programs of the two forms, by rising key.
    programs: Vec<Entry>,
    /// See [`Self::with_others`].
    others: Option<PathBuf>,
    gather_rows: bool,
}

impl Pack {
    /// Has Windows read all of the file, in order, while others go on. For whoever is about to look into every program: one by one, a hard disk
    /// takes ten times as long.
    pub fn read_ahead(&self) {
        let map = self.map.clone();
        let read = move || {
            let all = WIN32_MEMORY_RANGE_ENTRY { VirtualAddress: map.at.cast_mut().cast(), NumberOfBytes: map.len };
            // SAFETY: the view is there as long as this.
            if let Err(e) = unsafe { PrefetchVirtualMemory(GetCurrentProcess(), &[all], 0) } {
                tracing::debug!("the programs are read as they are needed: {e}");
            }
        };
        let _ = std::thread::Builder::new().name("pc-pack".into()).spawn(read);
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        let map = Map::of(path)?;
        let programs = index(map.bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self { map: Arc::new(map), programs, others: None, gather_rows: false })
    }

    /// Programs of a folder run in the place of the pack's, for tests: the code of `<hash>.<stage>.dxil`, with the bindings of the one it
    /// stands in for.
    pub(crate) fn with_others(self, folder: Option<PathBuf>) -> Self {
        Self { others: folder, gather_rows: false, ..self }.select_gather(Self::rows_requested())
    }

    pub(super) fn rows_requested() -> bool {
        std::env::var("POLKA_GATHER_ROWS").is_ok_and(|s| s.trim() == "1")
    }

    /// Both sets are embedded in the renderer. A change to the originals
    /// can also change which packs qualify for the four-row version.
    pub(super) fn gather_programs() -> impl Iterator<Item = &'static [u8]> {
        GATHER.iter().flat_map(|g| [g.original, g.rows])
    }

    fn select_gather(mut self, ask: bool) -> Self {
        self.gather_rows = false;
        if !ask {
            return self;
        }
        if self.others.is_some() {
            tracing::warn!("PC renderer: keeping the usual gather because a folder can replace its programs");
            return self;
        }
        for stage in &GATHER {
            match self.program(stage.key, Stage::Compute) {
                Ok(p) if &*p.code == stage.original => {}
                Ok(_) => {
                    tracing::warn!("PC renderer: keeping the usual gather, program {:016x} differs", stage.key);
                    return self;
                }
                Err(why) => {
                    tracing::warn!("PC renderer: keeping the usual gather, {why}");
                    return self;
                }
            }
        }
        self.gather_rows = true;
        tracing::info!("PC renderer: four rows for the two probe gathers and their path tracing passes");
        self
    }

    pub(super) fn gather_rows(&self) -> bool {
        self.gather_rows
    }

    /// The folder of such programs: the one `DARNER_PC_RENDER_SWAP` names (`0` or nothing: none), else `swap` beside the program where there is one.
    pub(crate) fn swap_folder() -> Option<PathBuf> {
        match std::env::var_os("DARNER_PC_RENDER_SWAP") {
            Some(named) if named.is_empty() || named == "0" => None,
            Some(named) => Some(named.into()),
            None => std::env::current_exe().ok()?.parent().map(|p| p.join("swap")).filter(|f| f.is_dir()),
        }
    }

    fn other(&self, hash: u64, stage: Stage) -> Option<Code> {
        let file = self.others.as_ref()?.join(format!("{hash:016x}.{}.dxil", name(stage).replace(' ', "-")));
        let map = Map::of(&file).ok()?;
        tracing::info!(file = %file.display(), "PC renderer: a program of a folder runs in the place of the pack's");
        Some(Code { bytes: Bytes::File(0, map.len), map: Arc::new(map) })
    }

    /// Whether it has a finished program `hash` of `stage`.
    pub(super) fn has(&self, hash: u64, stage: Stage) -> bool {
        self.entry((hash, stage, USUAL)).is_some()
    }

    fn entry(&self, key: (u64, Stage, u8)) -> Option<&Entry> {
        self.programs.binary_search_by(|e| e.key().cmp(&key)).ok().map(|i| &self.programs[i])
    }

    /// Program `hash` of `stage`; none where the pack does not have it or its binding data does not read ([`Self::program`] says which).
    pub fn find(&self, hash: u64, stage: Stage) -> Option<Program> {
        self.program(hash, stage).ok()
    }

    /// [`Self::find`] with the reason.
    pub fn program(&self, hash: u64, stage: Stage) -> Result<Program, String> {
        let entry = self.entry((hash, stage, USUAL)).ok_or_else(|| format!("no finished {} program {hash:016x} in the pack", name(stage)))?;
        let bindings = entry.read.get_or_init(|| {
            let read = Bindings::read(&self.map.bytes()[entry.at..entry.at + entry.bindings])?;
            let of = if stage == Stage::Quad { Stage::Pixel } else { stage };
            if read.stage == of { Ok(Arc::new(read)) } else { Err(format!("its binding data is that of a {} program", name(read.stage))) }
        });
        let bindings = bindings.clone().map_err(|e| format!("{} program {hash:016x}: {e}", name(stage)))?;
        Ok(Program { code: self.other(hash, stage).unwrap_or_else(|| self.code(entry)), bindings })
    }

    /// The code of a joined program: of `stage` `Mesh` under a key of [`super::joined`], of `Pixel` or `Quad` under the program's hash.
    /// What it reads stands with the usual form.
    pub fn joined(&self, key: u64, stage: Stage) -> Option<Code> {
        self.entry((key, stage, JOINED)).map(|e| self.code(e))
    }

    /// Neither half can be used by itself, with another partner or with a replacement.
    pub(super) fn paired(&self, mesh: (u64, &Code), pixel: (u64, &Code)) -> Option<[Code; 2]> {
        if !Arc::ptr_eq(&self.map, &mesh.1.map) || !Arc::ptr_eq(&self.map, &pixel.1.map) {
            return None;
        }
        self.pair_by_name(mesh.0, pixel.0)
    }

    fn pair_by_name(&self, mesh: u64, pixel: u64) -> Option<[Code; 2]> {
        let mut id = [0; 16];
        id[..8].copy_from_slice(&mesh.to_le_bytes());
        id[8..].copy_from_slice(&pixel.to_le_bytes());
        let key = u64::from_le_bytes(*blake3::hash(&id).as_bytes().first_chunk()?);
        let find = |stage| {
            let e = self.entry((key, stage, PAIRED))?;
            (self.map.bytes()[e.at..e.at + e.bindings] == id && e.code > 0).then(|| self.code(e))
        };
        Some([find(Stage::Mesh)?, find(Stage::Pixel)?])
    }

    fn code(&self, entry: &Entry) -> Code {
        let mut bytes = Bytes::File(entry.at + entry.bindings, entry.code);
        if self.gather_rows && entry.form == USUAL && entry.stage == Stage::Compute
            && let Some(g) = GATHER.iter().find(|g| g.key == entry.hash)
        {
            bytes = Bytes::Gather(g.rows);
        }
        Code { map: self.map.clone(), bytes }
    }

    /// The keys of its joined programs of `stage`, rising.
    #[cfg(test)]
    pub(crate) fn joined_keys(&self, stage: Stage) -> impl Iterator<Item = u64> + '_ {
        self.programs.iter().filter(move |e| e.form == JOINED && e.stage == stage).map(|e| e.hash)
    }

    /// The programs it has as they are.
    pub fn programs(&self) -> impl Iterator<Item = (u64, Stage)> + '_ {
        self.programs.iter().filter(|e| e.form == USUAL).map(|e| (e.hash, e.stage))
    }
}

/// The stage's name in a message.
pub(super) fn name(stage: Stage) -> &'static str {
    match stage {
        Stage::Quad => "quad mask pixel",
        Stage::Vertex => "vertex",
        Stage::Pixel => "pixel",
        Stage::Compute => "compute",
        Stage::Mesh => "mesh",
    }
}

/// The entries of the forms we use, sorted, every one inside the file and every code a container of its length.
fn index(file: &[u8]) -> Result<Vec<Entry>, String> {
    let u32_at = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().expect("four bytes"));
    let u64_at = |at: usize| u64::from_le_bytes(file[at..at + 8].try_into().expect("eight bytes"));
    if file.len() < HEAD || !file.starts_with(TAG) {
        return Err("not a pack of programs".to_owned());
    }
    let count = u32_at(8) as usize;
    let data = HEAD + count * ENTRY;
    if data > file.len() {
        return Err(format!("a list of {count} programs in {} bytes", file.len()));
    }
    let mut out = Vec::with_capacity(count);
    for e in (HEAD..data).step_by(ENTRY) {
        let (hash, stage, form) = (u64_at(e), file[e + 8], file[e + 9]);
        let (code, at, bindings) = (u32_at(e + 12) as usize, u64_at(e + 16), u32_at(e + 48) as usize);
        let end = at.checked_add((bindings + code) as u64);
        if at < data as u64 || end.is_none_or(|end| end > file.len() as u64) {
            return Err(format!("program {hash:016x} lies outside the file"));
        }
        let Some(&stage) = STAGES.get(usize::from(stage)) else {
            return Err(format!("program {hash:016x} of stage number {stage}"));
        };
        if form == PAIRED {
            let data = &file[at as usize..at as usize + bindings + code];
            if bindings != 16 || blake3::hash(data).as_bytes()[..24] != file[e + 24..e + 48] {
                tracing::warn!("PC renderer: damaged pair {hash:016x}, keeping both ordinary programs");
                continue;
            }
        }
        if matches!(form, USUAL | JOINED | PAIRED) {
            out.push(Entry { hash, stage, form, at: at as usize, bindings, code, read: OnceLock::new() });
        }
    }
    // (Written in this order; what a search depends on is not taken on trust.)
    out.sort_by_key(Entry::key);
    match out.windows(2).find(|p| p[0].key().cmp(&p[1].key()) == Ordering::Equal) {
        Some(twice) => Err(format!("program {:016x} stands in it twice", twice[0].hash)),
        None => Ok(out),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::bindings::tests::{Data, MESH, PIXEL, VERTEX};
    use super::*;

    /// The pack of this PC, for the tests that go through all of it (another one: `HUSTLER_TEST_PACK=<file>`).
    pub(crate) fn real() -> PathBuf {
        std::env::var_os("HUSTLER_TEST_PACK").map_or_else(|| PathBuf::from(r"WORK\Larp\bin-htest\shader-replace\native.pack"), PathBuf::from)
    }

    /// A pack to write: hash, stage, form, binding data, code.
    pub(crate) fn written(programs: &[(u64, u8, u8, Vec<u8>, Vec<u8>)]) -> Vec<u8> {
        let mut at = (HEAD + ENTRY * programs.len()) as u64;
        let mut out = TAG.to_vec();
        out.extend((programs.len() as u32).to_le_bytes());
        out.extend([0; 4]);
        for (hash, stage, form, bindings, code) in programs {
            out.extend(hash.to_le_bytes());
            out.extend([*stage, *form, 0, 0]);
            out.extend((code.len() as u32).to_le_bytes());
            out.extend(at.to_le_bytes());
            if *form == PAIRED {
                out.extend(&blake3::Hasher::new().update(bindings).update(code).finalize().as_bytes()[..24]);
            } else {
                out.extend([0xee; 24]);
            }
            out.extend((bindings.len() as u32).to_le_bytes());
            out.extend([0; 4]);
            at += (bindings.len() + code.len()) as u64;
        }
        for (.., bindings, code) in programs {
            out.extend(bindings);
            out.extend(code);
        }
        out
    }

    #[test]
    fn gather_rows_change_all_three_programs_or_none() {
        use super::super::bindings::tests::COMPUTE;
        let mut entries: Vec<_> = GATHER.iter().map(|s| (s.key, 3, USUAL, Data::of(COMPUTE).written(), s.original.to_vec())).collect();
        entries.sort_by_key(|e| e.0);
        let check = |p: &Pack, changed| {
            assert_eq!(p.gather_rows(), changed);
            for s in &GATHER {
                let q = p.program(s.key, Stage::Compute).unwrap();
                assert_eq!(&*q.code, if changed { s.rows } else { s.original });
                assert_ne!(s.original, s.rows);
            }
        };
        let p = pack("four-rows", &entries).select_gather(false);
        check(&p, false);
        let p = p.select_gather(true);
        check(&p, true);
        let p = Pack { others: Some("an-unused-folder".into()), ..p }.select_gather(true);
        assert!(!p.gather_rows());
        assert!(!pack("two-of-three", &entries[..2]).select_gather(true).gather_rows());
        entries[1].4[0] ^= 1;
        let p = pack("different-gather", &entries).select_gather(true);
        assert!(!p.gather_rows());
        for (hash, _, _, _, original) in entries {
            assert_eq!(&*p.program(hash, Stage::Compute).unwrap().code, original);
        }
    }

    #[test]
    fn both_original_hashes_select_one_whole_pair() {
        let (a, b) = (13_u64, 27_u64);
        let id = [a.to_le_bytes(), b.to_le_bytes()].concat();
        let key = u64::from_le_bytes(*blake3::hash(&id).as_bytes().first_chunk().unwrap());
        let mesh = (key, 4, PAIRED, id.clone(), b"mesh".to_vec());
        let pixel = (key, 2, PAIRED, id.clone(), b"pixel".to_vec());
        let both = pack("two-parts", &[mesh.clone(), pixel.clone()]);
        assert_eq!(both.programs().count(), 0);
        let [m, p] = both.pair_by_name(a, b).unwrap();
        assert_eq!((&m[..], &p[..]), (&b"mesh"[..], &b"pixel"[..]));
        assert!(both.pair_by_name(b, a).is_none());
        assert!(both.pair_by_name(a, b + 1).is_none());
        let one = pack("one-part", std::slice::from_ref(&mesh));
        assert!(one.pair_by_name(a, b).is_none());
        let other = one.code(&one.programs[0]);
        assert!(both.paired((a, &other), (b, &p)).is_none());
        let mut wrong = pixel;
        wrong.3[0] ^= 1;
        assert!(pack("wrong-part", &[mesh, wrong]).pair_by_name(a, b).is_none());
    }

    /// A pack of these programs from a file of its own.
    pub(crate) fn pack(name: &str, programs: &[(u64, u8, u8, Vec<u8>, Vec<u8>)]) -> Pack {
        let dir = std::env::temp_dir().join("darner_pc_render_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{name}-{}.pack", std::process::id()));
        std::fs::write(&path, written(programs)).unwrap();
        let pack = Pack::open(&path).unwrap();
        // (Mapped, it cannot go: the next run of the test writes over it.)
        let _ = std::fs::remove_file(&path);
        pack
    }

    #[test]
    fn a_program_is_found_by_hash_and_stage_with_its_bindings() {
        let pixel = Data::of(PIXEL).with_words(3).written();
        let pack = pack(
            "found",
            &[
                (7, 0, 0, Data::of(PIXEL).with_words(6).written(), b"the quad one".to_vec()),
                (7, 2, 0, pixel, b"the pixel one".to_vec()),
                (7, 2, 1, vec![1], b"another form".to_vec()),
                (7, 2, 2, vec![], b"joined".to_vec()),
                (3, 4, 0, Data::of(MESH).written(), b"a mesh".to_vec()),
                (4, 1, 0, Data::of(PIXEL).written(), b"says pixel".to_vec()),
                (5, 1, 0, b"VSH5 and nonsense".to_vec(), b"x".to_vec()),
            ],
        );
        let found = pack.find(7, Stage::Pixel).unwrap();
        assert_eq!((&found.code[..], found.bindings.word_count()), (&b"the pixel one"[..], 4));
        assert_eq!(pack.find(7, Stage::Quad).unwrap().bindings.word_count(), 8);
        assert_eq!(&pack.find(3, Stage::Mesh).unwrap().code[..], b"a mesh");
        assert_eq!(&pack.joined(7, Stage::Pixel).unwrap()[..], b"joined");
        assert!(pack.joined(3, Stage::Mesh).is_none() && pack.find(3, Stage::Vertex).is_none());
        assert_eq!(pack.program(3, Stage::Vertex).err().unwrap(), "no finished vertex program 0000000000000003 in the pack");
        assert!(pack.program(4, Stage::Vertex).err().unwrap().contains("that of a pixel program"));
        assert!(pack.program(5, Stage::Vertex).err().unwrap().contains("digest"));
        assert_eq!(pack.programs().count(), 5);
        // Read once, the binding data is the same one for everybody; the code outlives the pack.
        assert!(Arc::ptr_eq(&found.bindings, &pack.find(7, Stage::Pixel).unwrap().bindings));
        drop(pack);
        assert_eq!(&found.code[..], b"the pixel one");
    }

    #[test]
    fn a_program_of_a_folder_runs_in_the_place_of_the_packs() {
        let folder = std::env::temp_dir().join(format!("darner_pc_render_others_{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let code = b"another program of the same bindings";
        std::fs::write(folder.join("0000000000000007.quad-mask-pixel.dxil"), code).unwrap();
        let words = |n| Data::of(PIXEL).with_words(n).written();
        let programs = [(7, 0, 0, words(6), b"the quad one".to_vec()), (7, 2, 0, words(3), b"the pixel one".to_vec())];
        let pack = pack("others", &programs).with_others(Some(folder.clone()));
        let quad = pack.find(7, Stage::Quad).unwrap();
        assert_eq!((&quad.code[..], quad.bindings.word_count()), (&code[..], 8));
        assert_eq!(&pack.find(7, Stage::Pixel).unwrap().code[..], b"the pixel one");
        drop((quad, pack));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_file_that_is_no_pack_is_refused() {
        let good = written(&[(1, 2, 0, vec![1, 2], vec![3])]);
        assert_eq!(index(&good).unwrap().len(), 1);
        for n in 0..good.len() {
            assert!(index(&good[..n]).is_err(), "cut at {n}");
        }
        let mut huge = good.clone();
        huge[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(index(&huge).err().unwrap().contains("4294967295 programs"));
        let mut far = good.clone();
        far[HEAD + 16..HEAD + 24].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(index(&far).err().unwrap().contains("outside"));
        let mut stage = good;
        stage[HEAD + 8] = 5;
        assert!(index(&stage).err().unwrap().contains("stage number 5"));
        assert!(index(&written(&[(1, 2, 0, vec![], vec![]), (1, 2, 0, vec![], vec![])])).err().unwrap().contains("twice"));
        assert!(Pack::open(Path::new(r"C:\there is no such pack")).is_err());
    }

    /// The order the file is written in is not what the search depends on.
    #[test]
    fn a_pack_in_another_order_is_searched_as_well() {
        let programs: Vec<_> = [9u64, 2, 5, 7, 1].iter().map(|&h| (h, 1, 0, Data::of(VERTEX).written(), h.to_le_bytes().to_vec())).collect();
        let pack = pack("order", &programs);
        for h in [9u64, 2, 5, 7, 1] {
            assert_eq!(&pack.find(h, Stage::Vertex).unwrap().code[..], h.to_le_bytes());
        }
    }

    #[test]
    #[ignore = "needs a pack made with --pairs"]
    fn every_optional_pair_keeps_both_originals_and_matches() {
        use super::super::values;
        let pack = Pack::open(&real()).unwrap();
        let mut made = 0;
        for entry in pack.programs.iter().filter(|e| e.form == PAIRED) {
            let id = &pack.map.bytes()[entry.at..entry.at + entry.bindings];
            let mesh = u64::from_le_bytes(id[..8].try_into().unwrap());
            let pixel = u64::from_le_bytes(id[8..].try_into().unwrap());
            let m = pack.program(mesh, Stage::Mesh).unwrap();
            let p = pack.program(pixel, Stage::Pixel).unwrap();
            let [a,b] = pack.paired((mesh, &m.code), (pixel, &p.code)).unwrap();
            for (before, after) in [(&m.code, &a), (&p.code, &b)] {
                assert_ne!(before[4..20], after[4..20]);
                assert_eq!(after.len(), u32::from_le_bytes(after[24..28].try_into().unwrap()) as usize);
            }
            let error = values::misfit(&values::handed_on(&a).unwrap(), &values::taken(&b).unwrap(), true);
            assert_eq!(error, None, "{mesh:016x}/{pixel:016x}");
            made += 1;
        }
        println!("{} pairs with their originals and matching signatures", made / 2);
        assert!(made > 0 && made % 2 == 0);
    }

    /// (a) Every program of the real pack reads, as a program of its stage, and its code is one whole container.
    #[test]
    #[ignore = "needs the pack of the game's programs"]
    fn every_finished_program_reads() {
        let began = std::time::Instant::now();
        let pack = Pack::open(&real()).unwrap();
        let opened = began.elapsed();
        let mut count = std::collections::BTreeMap::new();
        let mut refused = Vec::new();
        for (hash, stage) in pack.programs() {
            match pack.program(hash, stage) {
                Ok(p) => {
                    let len = u32::from_le_bytes(p.code[24..28].try_into().unwrap()) as usize;
                    assert!(p.code.starts_with(b"DXBC") && len == p.code.len(), "{hash:016x}");
                    *count.entry(stage).or_insert(0) += 1;
                }
                Err(e) => refused.push(e),
            }
        }
        println!("opened in {opened:?}, all read after {:?}: {count:?}; refused: {refused:?}", began.elapsed());
        assert!(refused.is_empty());
        assert_eq!(count.values().sum::<usize>(), pack.programs().count());
    }
}
