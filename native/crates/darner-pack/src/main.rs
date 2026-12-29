//! `make-pack <the game's folder, or a created-shaders.bin> <render.pack> [--check] [--against <a ready pack>] [--threads n] [--amd | --other]`: makes the pack from
//! the game's files or collected containers. `--check` has each program looked at by Microsoft's validator (of the Windows SDK), `--against` says what a
//! ready pack has and ours has not (it is only looked at for its list).
//! For NVIDIA measurements, --trial-profile NAME selects a single optimizer profile for every translation.
//! It also requests validation and keeps its temporary work separate from ordinary builds.
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use darner_shader::emit::validator::Validator;
use darner_pack::{Card, hash, make_with_pairs, of_game};
use darner_shader::emit::pair_pack::Form;

/// The containers of Darner's file: `VICPSHD1`, then each behind its length.
fn collected(data: &[u8]) -> Result<Vec<&[u8]>, String> {
    let mut rest = data.strip_prefix(b"VICPSHD1").ok_or("no file of collected programs")?;
    let mut out = Vec::new();
    while let Some((len, behind)) = rest.split_first_chunk::<4>() {
        let Some((one, behind)) = behind.split_at_checked(u32::from_le_bytes(*len) as usize) else { break };
        out.push(one);
        rest = behind;
    }
    Ok(out)
}

/// The programs of a pack that the renderer looks for: hash, stage, form.
fn listed(path: &str) -> Result<BTreeSet<(u64, u8, u8)>, String> {
    use std::io::Read;
    let of = |e: std::io::Error| format!("{path}: {e}");
    let mut file = std::fs::File::open(path).map_err(of)?;
    let mut head = [0; 16];
    file.read_exact(&mut head).map_err(of)?;
    let mut list = vec![0; 56 * u32::from_le_bytes(head[8..12].try_into().expect("four")) as usize];
    file.read_exact(&mut list).map_err(of)?;
    Ok(list.chunks_exact(56).map(|e| (u64::from_le_bytes(e[..8].try_into().expect("eight")), e[8], e[9])).filter(|e| matches!(e.2, 0 | 2)).collect())
}

/// The validator of the Windows SDK: `dxil.dll`, or the compiler, which has had it inside since.
fn validator() -> Option<PathBuf> {
    Validator::default_path().or_else(|| {
        let kits = std::fs::read_dir(r"C:\Program Files (x86)\Windows Kits\10\bin").ok()?;
        kits.flatten().map(|v| v.path().join(r"x64\dxcompiler.dll")).filter(|p| p.is_file()).max()
    })
}

fn run() -> Result<(), String> {
    let (mut files, mut check, mut against, mut threads) = (Vec::new(), false, None, std::thread::available_parallelism().map_or(4, |n| n.get()));
    let mut card = Card { nvidia: true, amd: false, lanes: 32 };
    let mut pair_list = None;
    let mut trial = None;
    let mut arguments = std::env::args().skip(1);
    while let Some(a) = arguments.next() {
        match a.as_str() {
            "--check" => check = true,
            "--trial-profile" => {
                let name = arguments.next().ok_or("--trial-profile requires a name")?;
                darner_shader::emit::trial_profile(&name)?;
                trial = Some(name);
                check = true;
            }
            "--pairs" | "--pairs-step" => {
                let path = arguments.next().ok_or("provide a file of mesh and pixel hashes")?;
                let form = if a == "--pairs-step" { Form::Step } else { Form::Whole };
                if pair_list.replace((std::path::PathBuf::from(path), form)).is_some() {
                    return Err("provide only one pair list".into());
                }
                check = true;
            }
            "--against" => against = arguments.next(),
            "--threads" => threads = arguments.next().and_then(|n| n.parse().ok()).ok_or("--threads wants a number")?,
            "--amd" => card = Card { nvidia: false, amd: true, lanes: 64 },
            "--other" => card = Card { nvidia: false, amd: false, lanes: 32 },
            _ => files.push(a),
        }
    }
    let [from, to] = &files[..] else { return Err("make-pack <created-shaders.bin> <render.pack> [--check] [--against <pack>] [--threads n] [--amd | --other] [--trial-profile name]".to_owned()) };
    if std::env::var("POLKA_FOG_LISTS").is_ok_and(|v| v.trim() == "1") {
        if !card.nvidia || card.lanes != 32 || threads == 0 {
            return Err("the fog trial needs NVIDIA and at least one worker".into());
        }
        println!("POLKA_FOG_LISTS=1, validating the second set of fog tiles");
        check = true;
    }
    if trial.is_some() && (!card.nvidia || threads == 0 || pair_list.is_some()) {
        return Err("a trial profile needs NVIDIA, at least one worker and no pair list".into());
    }
    let of = |e: std::io::Error| format!("{from}: {e}");
    let containers = if std::path::Path::new(from).is_dir() {
        of_game(from.as_ref(), threads).map_err(of)?
    } else {
        collected(&std::fs::read(from).map_err(of)?)?.into_iter().map(|c| (hash(c), c.to_vec())).collect()
    };
    // (One each: a validator takes one program at a time.)
    let validators: Vec<Mutex<Validator>> = if check { (0..threads).map(|_| Validator::load(validator().as_deref()).map(Mutex::new)).collect::<Result<_, _>>()? } else { Vec::new() };
    let turn = AtomicUsize::new(0);
    let refused = Mutex::new(Vec::new());
    std::panic::set_hook(Box::new(|_| {}));
    let began = Instant::now();
    let on = |key: &str| std::env::var(key).is_ok_and(|v| v.trim() == "1");
    let (loads, alu, sink) = (on("POLKA_LOCAL_LOADS"), on("POLKA_LOCAL_ALU"), on("POLKA_SINK_LOADS"));
    if (loads || alu || sink) && (!card.nvidia || card.lanes != 32) {
        return Err("POLKA_LOCAL_LOADS, POLKA_LOCAL_ALU and POLKA_SINK_LOADS are for the NVIDIA pack alone".to_owned());
    }
    darner_shader::emit::moon_pack::configure(loads, alu, sink);
    println!("POLKA_LOCAL_LOADS={loads} POLKA_LOCAL_ALU={alu} POLKA_SINK_LOADS={sink}");
    // (Its own work folder: what was made without them is not taken for made with them.)
    let shifts = on("POLKA_SHORT_SHIFTS");
    darner_shader::emit::moon_pack::short_shifts(shifts);
    let masks = on("POLKA_MASK_CHAINS");
    darner_shader::emit::moon_pack::mask_chains(masks);
    let mut suffix = if loads || alu || sink { format!(".moon{}{}{}", u8::from(loads), u8::from(alu), u8::from(sink)) } else { String::new() };
    if masks {
        suffix.push_str(".masks1");
        println!("POLKA_MASK_CHAINS=1");
    }
    if shifts {
        suffix.push_str(".shifts1");
        println!("POLKA_SHORT_SHIFTS=1");
    }
    if let Some(name) = trial {
        suffix.push_str(".profile-");
        suffix.push_str(&name);
        println!("NVIDIA shader trial profile {name}, validation on");
    }
    // A resumed pack can reuse programs by source hash alone. Keep incomplete
    // 1.2.0 translations separate from the corrected compute graph programs.
    let (out, work) = (std::path::Path::new(to), std::path::PathBuf::from(format!("{to}.work.face1{suffix}")));
    std::fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
    let said = std::cell::Cell::new(0);
    let went = make_with_pairs(
        &containers,
        card,
        &work,
        out,
        threads,
        &|m| {
            if check {
                let v = &validators[turn.fetch_add(1, Relaxed) % validators.len()];
                // (A copy: the validator writes its own digest into what it is shown.)
                if let Err(why) = v.lock().unwrap_or_else(|e| e.into_inner()).validate(&mut m.code.clone()) {
                    if m.form == darner_pack::PAIRED {
                        return Err(format!("invalid paired DXIL: {why}"));
                    }
                    refused.lock().unwrap_or_else(|e| e.into_inner()).push((m.hash, m.stage, why));
                }
            }
            Ok(())
        },
        &|done, all| {
            if 10 * done / all.max(1) > said.replace(10 * done / all.max(1)) {
                eprintln!("{done} of {all}, {:.0} s", began.elapsed().as_secs_f64());
            }
        },
        pair_list.as_ref().map(|(path, form)| (path.as_path(), *form)),
    )?;
    std::fs::remove_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
    println!("{} containers in {:.0} s: quad {}, vertex {}, pixel {}, compute {}, mesh {} made ({} ours), {} joined, {} kept from before", containers.len(), began.elapsed().as_secs_f64(), went.made[0], went.made[1], went.made[2], went.made[3], went.made[4], went.ours, went.joined, went.kept);
    let mut why: BTreeMap<&str, usize> = BTreeMap::new();
    went.missing.iter().for_each(|m| *why.entry(&m.why).or_default() += 1);
    println!("ours compiled by DXC {}", darner_pack::DXC);
    println!("blocks reordered [loads, arithmetic], programs with loads sunk: {:?} (every translation counted, retries too)", darner_shader::emit::moon_pack::changed_blocks());
    if masks {
        let [chains, joins] = darner_shader::emit::moon_pack::folded_masks();
        println!("integer masks folded, including retries: {chains} chains, {joins} joins");
    }
    if shifts {
        println!("integer shifts shortened, including retries: {}", darner_shader::emit::moon_pack::shortened_shifts());
    }
    println!("{} not made", went.missing.len());
    why.iter().for_each(|(why, n)| println!("  {n}: {why}"));
    let refused = refused.into_inner().unwrap_or_else(|e| e.into_inner());
    if check {
        println!("{} refused by the validator", refused.len());
        let mut kinds: BTreeMap<String, (usize, String)> = BTreeMap::new();
        for (hash, stage, why) in &refused {
            let first = why.lines().find(|l| l.contains("error")).or(why.lines().next()).unwrap_or_default();
            let class: String = first.chars().filter(|c| !c.is_ascii_digit()).take(150).collect();
            kinds.entry(class).or_insert_with(|| (0, format!("{hash:016x} {stage:?}: {first}"))).0 += 1;
        }
        kinds.values().for_each(|(n, one)| println!("  {n}: such as {one}"));
    }
    if let Some(ready) = against {
        let (ready, made) = (listed(&ready)?, listed(to)?);
        let lacks: Vec<_> = ready.difference(&made).collect();
        println!("the ready pack has {}, ours {}; {} of the ready one's are not in ours, {} of ours not in the ready one", ready.len(), made.len(), lacks.len(), made.difference(&ready).count());
        for form in [0, 2] {
            println!("  form {form}: {:?}", (0..5).map(|s| lacks.iter().filter(|l| l.1 == s && l.2 == form).count()).collect::<Vec<_>>());
        }
        lacks.iter().filter(|l| l.2 == 0).take(40).for_each(|l| println!("  {:016x} stage {}", l.0, l.1));
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}
