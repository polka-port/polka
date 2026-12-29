//! The texts of the F1 menu: Darner's own in every language it has (`locales/*.json`), as a table in the program.
mod build_pictures;

use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;

struct Locale {
    tag: String,
    name: String,
    aliases: Vec<String>,
    messages: BTreeMap<String, String>,
}

struct Parser<'a> {
    src: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        let src = src.strip_prefix('\u{feff}').unwrap_or(src);
        Self { src: src.as_bytes(), pos: 0 }
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.src.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.src.get(self.pos).copied()
    }

    fn expect(&mut self, expected: u8) -> Result<(), String> {
        self.skip_ws();
        match self.src.get(self.pos) {
            Some(&b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            Some(&b) => Err(format!("expected {:?} at byte {}, got {:?}", expected as char, self.pos, b as char)),
            None => Err(format!("expected {:?} at EOF", expected as char)),
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        let mut val = 0u16;
        for _ in 0..4 {
            let b = *self.src.get(self.pos).ok_or("unexpected EOF in \\u escape")?;
            self.pos += 1;
            let digit = match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                b'A'..=b'F' => b - b'A' + 10,
                _ => return Err(format!("invalid hex digit {:?} in \\u escape", b as char)),
            };
            val = (val << 4) | u16::from(digit);
        }
        Ok(val)
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        while self.pos < self.src.len() {
            let b = self.src[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.src.get(self.pos).ok_or("unexpected EOF after \\")?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if self.src.get(self.pos..self.pos + 2) != Some(b"\\u") {
                                return Err("unpaired high surrogate in \\u escape".into());
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err("invalid low surrogate in \\u escape".into());
                            }
                            let cp = 0x10000 + (((u32::from(code) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
                            let ch = char::from_u32(cp).ok_or("invalid Unicode scalar value")?;
                            out.push(ch);
                        } else {
                            let ch = char::from_u32(u32::from(code)).ok_or("invalid Unicode scalar value")?;
                            out.push(ch);
                        }
                    }
                    other => return Err(format!("unsupported escape \\{}", other as char)),
                }
                continue;
            }
            if b < 0x20 {
                return Err(format!("unescaped control byte 0x{b:02X} in string"));
            }
            let rest = std::str::from_utf8(&self.src[self.pos..]).map_err(|e| format!("invalid UTF-8: {e}"))?;
            let ch = rest.chars().next().unwrap();
            out.push(ch);
            self.pos += ch.len_utf8();
        }
        Err("unterminated string".into())
    }

    fn parse_string_array(&mut self) -> Result<Vec<String>, String> {
        self.expect(b'[')?;
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(items);
        }
        loop {
            items.push(self.parse_string()?);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(items);
                }
                other => return Err(format!("expected ',' or ']' in array, got {other:?}")),
            }
        }
    }

    fn parse_messages(&mut self) -> Result<BTreeMap<String, String>, String> {
        self.expect(b'{')?;
        let mut map = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(map);
        }
        loop {
            let key = self.parse_string()?;
            self.expect(b':')?;
            let val = self.parse_string()?;
            if map.insert(key.clone(), val).is_some() {
                return Err(format!("duplicate message key {key:?}"));
            }
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(map);
                }
                other => return Err(format!("expected ',' or '}}' in messages, got {other:?}")),
            }
        }
    }

    fn parse_locale(&mut self) -> Result<Locale, String> {
        self.expect(b'{')?;
        let mut tag = None;
        let mut name = None;
        let mut aliases = Vec::new();
        let mut messages = None;

        if self.peek() != Some(b'}') {
            loop {
                let field = self.parse_string()?;
                self.expect(b':')?;
                match field.as_str() {
                    "tag" => tag = Some(self.parse_string()?),
                    "name" => name = Some(self.parse_string()?),
                    "aliases" => aliases = self.parse_string_array()?,
                    "messages" => messages = Some(self.parse_messages()?),
                    other => return Err(format!("unknown top-level field {other:?}")),
                }
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b'}') => {
                        self.pos += 1;
                        break;
                    }
                    other => return Err(format!("expected ',' or '}}' at top level, got {other:?}")),
                }
            }
        } else {
            self.pos += 1;
        }
        if self.peek().is_some() {
            return Err(format!("trailing content at byte {}", self.pos));
        }

        Ok(Locale {
            tag: tag.ok_or("missing \"tag\"")?,
            name: name.ok_or("missing \"name\"")?,
            aliases,
            messages: messages.ok_or("missing \"messages\"")?,
        })
    }
}

/// `forward/nvngx.rs` as a library in `OUT_DIR`, which `render/neural_direct.rs` has in it. (As in Darner's build.)
fn forwarder() {
    println!("cargo:rerun-if-changed=forward/nvngx.rs");
    let var = |name: &str| std::env::var_os(name).expect("cargo sets it");
    // (A cross build names its linker to cargo, which hands it on.)
    let linker = std::env::var_os("RUSTC_LINKER").map(|path| {
        let mut arg = std::ffi::OsString::from("linker=");
        arg.push(path);
        ["-C".into(), arg]
    });
    let status = std::process::Command::new(var("RUSTC"))
        .args(["--crate-type", "cdylib", "--crate-name", "darner_nvngx", "--edition", "2021"])
        .args(["-C", "opt-level=2", "-C", "panic=abort", "-C", "strip=symbols", "-C", "target-feature=+crt-static"])
        // (A debug record would name this machine's folders in the program.)
        .args(["-C", "link-arg=/DEBUG:NONE"])
        .arg("--target")
        .arg(var("TARGET"))
        .arg("-o")
        .arg(Path::new(&var("OUT_DIR")).join("darner_nvngx.dll"))
        .arg("forward/nvngx.rs")
        .args(linker.into_iter().flatten())
        .status()
        .expect("rustc runs");
    assert!(status.success(), "forward/nvngx.rs did not compile");
}

// Standalone compute shader, outside the title replacement pack. Keep the
// generated DXIL in OUT_DIR so a source-only patch needs no binary sidecar.
fn records_shader() {
    use std::path::PathBuf;
    println!("cargo:rerun-if-changed=shaders/pt/records.hlsl");
    println!("cargo:rerun-if-env-changed=DXC");
    let dxc = std::env::var_os("DXC").filter(|p| !p.is_empty()).map(PathBuf::from).or_else(|| {
        std::fs::read_dir(r"C:\Program Files (x86)\Windows Kits\10\bin").into_iter().flatten().flatten()
            .map(|dir| dir.path().join(r"x64\dxc.exe")).filter(|p| p.is_file()).max()
    }).unwrap_or_else(|| PathBuf::from("dxc"));
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("records.dxil");
    let status = std::process::Command::new(&dxc)
        .args(["-T", "cs_6_6", "-E", "main", "-HV", "2021", "-O3", "-Qstrip_reflect", "-Qstrip_debug", "-Fo"])
        .arg(out).arg("shaders/pt/records.hlsl").status().expect("DXC for records.hlsl");
    assert!(status.success(), "records.hlsl failed: {status}");
    println!("cargo:rerun-if-changed=shaders/pt/hit.hlsli");
    println!("cargo:rerun-if-changed=shaders/pt/sun.hlsl");
    println!("cargo:rerun-if-changed=../../shaders/replace/view_heap_layout.hlsli");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("sun.dxil");
    let status = std::process::Command::new(&dxc)
        .args(["-T", "cs_6_6", "-E", "main", "-HV", "2021", "-O3", "-Qstrip_reflect", "-Qstrip_debug", "-Fo"])
        .arg(out).arg("shaders/pt/sun.hlsl").status().expect("DXC for sun.hlsl");
    assert!(status.success(), "sun.hlsl failed: {status}");
    println!("cargo:rerun-if-changed=shaders/pt/mirror.hlsl");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("mirror.dxil");
    let status = std::process::Command::new(&dxc)
        .args(["-T","cs_6_6","-E","main","-HV","2021","-O3","-Qstrip_reflect","-Qstrip_debug","-Fo"])
        .arg(out).arg("shaders/pt/mirror.hlsl").status().expect("DXC for mirror.hlsl");
    assert!(status.success(), "mirror.hlsl failed: {status}");
    println!("cargo:rerun-if-changed=shaders/pt/temporal.hlsli");
    println!("cargo:rerun-if-changed=shaders/pt/gi.hlsl");
    println!("cargo:rerun-if-changed=../../shaders/replace/view_heap_layout.hlsli");
    let folder = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    // Keep the original programs too. Only a pack that already has
    // all three matching shaders can use the four-row argument layout.
    let replace = PathBuf::from("../../shaders/replace");
    println!("cargo:rerun-if-changed=../../shaders/replace/final_gather.hlsli");
    for key in ["bad01f53f53248e5", "2dc364df5d3278b8", "940c2635dc1312f4"] {
        let source = replace.join(format!("{key}.compute.hlsl"));
        println!("cargo:rerun-if-changed={}", source.display());
        for suffix in ["original", "rows"] {
            let mut compiler = std::process::Command::new(&dxc);
            if suffix == "rows" {
                compiler.arg("-DPOLKA_GATHER_ROWS=1");
            }
            let status = compiler
                .args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021", "-O3", "-Qstrip_reflect", "-Qstrip_debug"])
                .args(["-DDARNER_VIEW_HEAP_SIZE=1000000u", "-DDARNER_PACK_TABLES", "-I"])
                .arg(&replace).arg(&source).arg("-Fo").arg(folder.join(format!("{key}.{suffix}.dxil")))
                .status().expect("DXC for gather rows");
            assert!(status.success(), "gather {key} {suffix} failed: {status}");
        }
    }
    println!("cargo:rerun-if-changed=shaders/pt/gi_queue.hlsli");
    println!("cargo:rerun-if-changed=shaders/pt/gi_packet.hlsli");
    println!("cargo:rerun-if-changed=shaders/pt/gi_local.hlsli");
    let single = "-DGI_SINGLE_FRAME=1";
    let tiles = "-DGI_TILE_VIEWS=1";
    let layers = "-DGI_LAYERED_QUERY=1";
    let rows = "-DGI_CELL_ROWS=1";
    let trace = "-DGI_QUEUE_WRITE=1";
    let shade = "-DGI_QUEUE_READ=1";
    let planes = "-DGI_QUEUE_PLANES=1";
    for (file, flags) in [
        ("gi.dxil", &[][..]),
        ("gi_single.dxil", &[single]),
        ("gi_tiles.dxil", &[single, tiles]),
        ("gi_layers.dxil", &[single, tiles, layers]),
        ("gi_rows.dxil", &[single, tiles, rows]),
        ("gi_both.dxil", &[single, tiles, layers, rows]),
        ("gi_clear.dxil", &[single, "-DGI_QUEUE_CLEAR=1"]),
        ("gi_trace.dxil", &[single, trace]),
        ("gi_local.dxil", &[single, "-DGI_QUEUE_PACKETS=1", "-DGI_LOCAL_HITS=1"]),
        ("gi_local_sun.dxil", &[single, "-DGI_QUEUE_PACKETS=1", "-DGI_LOCAL_HITS=1", "-DGI_LOCAL_SUN=1"]),
        ("gi_local_layers.dxil", &[single, tiles, layers, "-DGI_QUEUE_PACKETS=1", "-DGI_LOCAL_HITS=1", "-DGI_LOCAL_SUN=1"]),
        ("gi_trace_packets.dxil", &[single, trace, "-DGI_QUEUE_PACKETS=1"]),
        ("gi_trace_sectors.dxil", &[single, trace, "-DGI_QUEUE_PACKETS=1", "-DGI_QUEUE_SECTORS=1"]),
        ("gi_trace_packet_layers.dxil", &[single, trace, "-DGI_QUEUE_PACKETS=1", layers]),
        ("gi_trace_packet_wave.dxil", &[single, trace, "-DGI_QUEUE_PACKETS=1", layers, "-DGI_PACKET_WAVE=1"]),
        ("gi_trace_packet_adjacent.dxil", &[single, trace, "-DGI_QUEUE_PACKETS=1", layers, "-DGI_PACKET_ADJACENT=1"]),
        ("gi_trace_materials.dxil", &[single, trace, "-DGI_QUEUE_PACKETS=1", "-DGI_QUEUE_MATERIALS=1"]),
        ("gi_shade.dxil", &[single, shade]),
        ("gi_shade_sun.dxil", &[single, shade, layers]),
        ("gi_shade_strips.dxil", &[single, shade, "-DGI_QUEUE_STRIPS=1"]),
        ("gi_shade_strips_sun.dxil", &[single, shade, layers, "-DGI_QUEUE_STRIPS=1"]),
        ("gi_trace_tiles.dxil", &[single, trace, tiles]),
        ("gi_shade_tiles.dxil", &[single, shade, tiles]),
        ("gi_trace_planes.dxil", &[single, trace, planes]),
        ("gi_shade_planes.dxil", &[single, shade, planes]),
        ("gi_trace_mix.dxil", &[single, trace, planes, tiles]),
        ("gi_shade_mix.dxil", &[single, shade, planes, tiles]),
        ("gi_trace_layers.dxil", &[single, trace, planes, tiles, layers]),
        ("gi_shade_layers.dxil", &[single, shade, planes, tiles, layers, rows]),
        ("gi_trace_light.dxil", &[single, trace, "-DGI_QUEUE_LIGHT=1"]),
        ("gi_shade_light.dxil", &[single, shade, "-DGI_QUEUE_LIGHT=1"]),
        ("gi_trace_split.dxil", &[single, trace, tiles, planes, "-DGI_QUEUE_LIGHT=1"]),
        ("gi_shade_split.dxil", &[single, shade, tiles, planes, "-DGI_QUEUE_LIGHT=1"]),
        ("gi_trace_far.dxil", &[single, trace, "-DGI_QUEUE_FAR=1"]),
        ("gi_shade_far.dxil", &[single, shade, "-DGI_QUEUE_FAR=1"]),
        ("gi_trace_far_mix.dxil", &[single, trace, tiles, planes, "-DGI_QUEUE_FAR=1"]),
        ("gi_shade_far_mix.dxil", &[single, shade, tiles, planes, "-DGI_QUEUE_FAR=1"]),
    ] {
        let mut compiler = std::process::Command::new(&dxc);
        compiler.args(flags);
        let status = compiler.args(["-T", "cs_6_6", "-E", "main", "-HV", "2021", "-O3", "-Qstrip_reflect", "-Qstrip_debug", "-Fo"])
            .arg(folder.join(file)).arg("shaders/pt/gi.hlsl").status().expect("DXC for gi.hlsl");
        assert!(status.success(), "{file} failed: {status}");
    }
}

fn main() {
    records_shader();
    println!("cargo:rerun-if-changed=build.rs");
    build_pictures::write();
    forwarder();
    let dir = Path::new("../../locales");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .collect();
    files.sort();
    for path in &files {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    let locales: Vec<Locale> = files
        .iter()
        .map(|path| {
            let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            Parser::new(&text)
                .parse_locale()
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        })
        .collect();
    let english = locales
        .iter()
        .position(|locale| locale.tag == "en")
        .expect("missing English catalog");
    let mut output = format!("const ENGLISH: usize = {english};\nconst CATALOGS: &[Catalog] = &[\n");
    for (i, locale) in locales.iter().enumerate() {
        let path = &files[i];
        assert!(
            !locale.tag.trim().is_empty() && !locale.name.trim().is_empty(),
            "{}: missing language tag or name",
            path.display()
        );
        assert!(
            !locales[..i].iter().any(|other| other.tag.eq_ignore_ascii_case(&locale.tag)),
            "{}: duplicate language tag {:?}",
            path.display(),
            locale.tag,
        );
        writeln!(
            output,
            "Catalog {{ tag: {:?}, name: {:?}, aliases: &{:?}, messages: &[",
            locale.tag, locale.name, locale.aliases
        )
        .unwrap();
        for (key, text) in &locale.messages {
            assert!(
                key.contains('.')
                    && key.split('.').all(|part| {
                        !part.is_empty()
                            && part
                                .bytes()
                                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                    }),
                "{}: invalid message key {key:?}",
                path.display(),
            );
            assert!(
                locales[english].messages.contains_key(key),
                "{}: message key {key:?} has no English text",
                path.display(),
            );
            writeln!(output, "({key:?}, {text:?}),").unwrap();
        }
        output.push_str("]},\n");
    }
    output.push_str("];\n");
    let out = std::env::var_os("OUT_DIR").unwrap();
    std::fs::write(Path::new(&out).join("locales.rs"), output).unwrap();
}
