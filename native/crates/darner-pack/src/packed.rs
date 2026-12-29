//! Opt-in offline mesh/pixel builds. Each row names the two original programs, never an ordinal.
//! The normal pack remains complete. A rejected pair never changes one of the normal programs.
use super::*;
use darner_shader::emit::pair_pack::{self, Form, Kept};

pub const PAIRED: u8 = 3;

fn read(text: &str) -> Result<Vec<[u64; 2]>, String> {
    let mut result = BTreeSet::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() { continue; }
        let word = |s: Option<&str>| s.filter(|v| v.len() == 16).and_then(|v| u64::from_str_radix(v, 16).ok());
        let mut fields = line.split_ascii_whitespace();
        let (Some(mesh), Some(pixel), None) = (word(fields.next()), word(fields.next()), fields.next()) else {
            return Err(format!("row {} needs one mesh hash and one pixel hash, each 16 hexadecimal digits", i + 1));
        };
        result.insert([mesh, pixel]);
    }
    if result.is_empty() { return Err("empty mesh and pixel list".to_owned()); }
    Ok(result.into_iter().collect())
}

fn tag([mesh, pixel]: [u64; 2]) -> [u8; 16] {
    let mut id = [0; 16];
    id[..8].copy_from_slice(&mesh.to_le_bytes());
    id[8..].copy_from_slice(&pixel.to_le_bytes());
    id
}

fn key(tag: &[u8; 16]) -> u64 {
    u64::from_le_bytes(*blake3::hash(tag).as_bytes().first_chunk().expect("eight digest bytes"))
}

fn compile(ids: [u64; 2], base: [&Made; 2], inputs: [&[u8]; 2], form: Form) -> Result<[Made; 2], Kept> {
    if !pair_pack::may_gain(&base[0].code, &base[1].code, form) {
        return Err(Kept::No("little to send"));
    }
    let translate = |i: usize| {
        let container = inputs[i];
        let native = native(container)?;
        let host = emit::with_agreed_branches(AGREED.contains(&ids[i]), || bound(true, || emit::translate(container))).map_err(|e| e.to_string())?;
        if bindings::written(&host, &native, &[])? != base[i].bindings {
            return Err(format!("changed bindings of {:016x}", ids[i]));
        }
        Ok(host)
    };
    let programs = pair_pack::pack(|| translate(0), || translate(1), |h| &h.dxil, form)?;
    let id = tag(ids);
    let make = |stage, host: HostShader| Made { hash: key(&id), stage, bindings: id.to_vec(), code: host.dxil, ours: false, form: PAIRED };
    let [mesh, pixel] = programs;
    Ok([make(Stage::Mesh, mesh), make(Stage::Pixel, pixel)])
}

pub(super) fn add(
    path: &Path, form: Form, inputs: &[(u64, &[u8])], state: &Mutex<State<'_>>, check: Check<'_>, threads: usize,
) -> Result<(), String> {
    let pairs = read(&std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?)?;
    let containers: HashMap<_, _> = inputs.iter().copied().collect();
    let mut keys = HashSet::new();
    for &pair in &pairs {
        if !keys.insert(key(&tag(pair))) { return Err("duplicate key for different mesh and pixel pairs".into()); }
    }
    let held = || state.lock().unwrap_or_else(|e| e.into_inner());
    let counts = Mutex::new((0usize, 0usize, BTreeMap::<&'static str, usize>::new(), Vec::new()));
    let one = |n: usize| {
        let ids = pairs[n];
        let prepare = || {
            let [a,b] = ids.map(|hash| containers.get(&hash).copied());
            let (Some(a), Some(b)) = (a,b) else { return Err(Kept::No("program absent")); };
            let load = |hash, stage| -> Result<Made, Kept> {
                let mut state = held();
                let result = state.pack.kept(hash).map_err(|err| Kept::Failed(format!("reading {hash:016x}: {err}")))?;
                result.into_iter().flatten().find(|v| !v.ours && v.stage == stage).ok_or(Kept::No("another program or stage"))
            };
            let mesh = load(ids[0], Stage::Mesh)?;
            let pixel = load(ids[1], Stage::Pixel)?;
            let pair = compile(ids, [&mesh,&pixel], [a,b], form)?;
            for part in &pair {
                check(part).map_err(Kept::Failed)?;
            }
            Ok(pair)
        };
        let result = match guarded(|| Ok(prepare())) {
            Ok(r) => r,
            Err(e) => Err(Kept::Failed(e)),
        };
        let mut report = counts.lock().unwrap_or_else(|e| e.into_inner());
        match result {
            Ok([mesh, pixel]) => {
                let mut state = held();
                state.add(Ok(mesh), false);
                state.add(Ok(pixel), false);
                report.0 += 1;
            }
            Err(Kept::No(reason)) => *report.2.entry(reason).or_default() += 1,
            Err(Kept::Failed(why)) => {
                report.1 += 1;
                if report.3.len() < 10 {
                    report.3.push(format!("{:016x}/{:016x}: {why}", ids[0], ids[1]));
                }
            }
        }
    };
    each(pairs.len(), threads, &one, &|_| {}).map_err(|e| e.to_string())?;
    let (made, failed, reasons, seen) = counts.into_inner().unwrap_or_else(|e| e.into_inner());
    eprintln!("paired {form:?}: {made} of {} pairs, {failed} failed, kept: {reasons:?}", pairs.len());
    for line in seen { eprintln!("{line}"); }
    if failed > 0 || made == 0 { return Err("paired programs require a nonempty, validated build".into()); }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pair_is_named_by_both_programs_in_stage_order() {
        let ab = "1234567890abcdef 987654321abcdef0";
        let rows = read(&format!("{ab}\n{ab}\n987654321abcdef0 1234567890abcdef\n")).unwrap();
        assert_eq!(rows.len(), 2);
        assert_ne!(key(&tag(rows[0])), key(&tag(rows[1])));
        assert_eq!(key(&tag(rows[0])), key(&tag([0x1234567890abcdef, 0x987654321abcdef0])));
        for bad in ["", "aa bb", "0000000000000000", &format!("{ab} trailing")] {
            assert!(read(bad).is_err());
        }
    }
}
