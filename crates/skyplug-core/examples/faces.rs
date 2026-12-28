//! Checks the face shapes against the game's own finished faces: builds each head part of every `Skyrim.esm` character from
//! its sliders and presets, and says how far the worst vertex is from the face model the game ships (`facegeom`, in the game's
//! own archives, which has them baked in). Reads only.
//!
//! cargo run --release --example faces -- "<Skyrim's Data folder>"

use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{Context, Result};
use skyplug_core::assets::AssetResolver;
use skyplug_core::hair::HairCatalog;
use skyplug_core::records::PluginFile;
use skyplug_core::{face, nif, tri};

fn floats(b: &[u8]) -> Vec<f32> {
    b.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect()
}

fn main() -> Result<()> {
    let data = PathBuf::from(std::env::args().nth(1).context("give Skyrim's Data folder")?);
    let game_archive = |p: &PathBuf| p.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().starts_with("skyrim - ")) && p.extension().is_some_and(|e| e == "bsa");
    let archives: Vec<PathBuf> = std::fs::read_dir(&data)?.flatten().map(|e| e.path()).filter(game_archive).collect();
    // No loose files: a folder that isn't there.
    let resolver = AssetResolver::new(data.join("no such folder"), archives);
    let parts = HairCatalog::open(&data, &["Skyrim.esm".into()]);
    let plugin = PluginFile::open(data.join("Skyrim.esm"))?;
    let races: HashMap<u32, String> = plugin.records(b"RACE")?.records.iter().map(|r| (r.form_id, r.editor_id().unwrap_or_default())).collect();
    let mut tris: HashMap<String, Option<tri::Tri>> = HashMap::new();
    let mut found: HashMap<String, Vec<(f32, String)>> = HashMap::new();
    for npc in &plugin.records(b"NPC_")?.records {
        let sub = |kind: &[u8; 4]| npc.subrecords().find(|s| s.is(kind)).map(|s| s.data.to_vec());
        let (Some(sliders), Some(presets), Some(race), Some(config)) = (sub(b"NAM9"), sub(b"NAMA"), sub(b"RNAM"), sub(b"ACBS")) else { continue };
        let Some(finished) = resolver.read_asset(&format!("meshes/actors/character/facegendata/facegeom/skyrim.esm/{:08x}.nif", npc.form_id))? else { continue };
        let Ok(finished) = nif::parse(&finished) else { continue };
        let race = races.get(&u32::from_le_bytes(race[..4].try_into()?)).cloned().unwrap_or_default();
        let presets: Vec<i32> = presets.chunks_exact(4).map(|c| i32::from_le_bytes(c.try_into().unwrap())).collect();
        let sliders = face::shapes(&race, &floats(&sliders), &presets);
        let thin = 1.0 - sub(b"NAM7").map_or(100.0, |w| floats(&w)[0]) / 100.0;
        // A finished face has its parts by name, the ones the race gives too.
        for theirs in &finished.meshes {
            let Some(part) = parts.all().iter().find(|p| p.editor_id.eq_ignore_ascii_case(&theirs.name) && !p.model.is_empty()) else { continue };
            let Some(Ok(mut model)) = resolver.read_asset(&part.model)?.map(|b| nif::parse(&b)) else { continue };
            let Some(ours) = model.meshes.first_mut().filter(|m| m.positions.len() == theirs.positions.len()) else { continue };
            let strengths = [
                (&part.shapes.race, vec![(face::race_shape(&race).to_string(), 1.0)]),
                (&part.shapes.expressions, vec![(face::THIN_SHAPE.to_string(), thin)]),
                (&part.shapes.sliders, sliders.clone()),
            ];
            for (file, strengths) in strengths.iter().filter(|(f, _)| !f.is_empty()) {
                let shapes = tris.entry(file.to_string()).or_insert_with(|| match resolver.read_asset(file).ok().flatten().map(|b| tri::parse(&b)) {
                    Some(Ok(t)) => Some(t),
                    Some(Err(e)) => {
                        println!("{file}: {e:#}");
                        None
                    }
                    None => {
                        println!("{file}: not in the game's archives");
                        None
                    }
                });
                if let Some(t) = shapes {
                    if !ours.shift(&t.sum(strengths.iter().map(|(n, s)| (n.as_str(), *s)))) {
                        println!("{file}: {} vertices for a model of {}", t.vertices, ours.positions.len());
                    }
                }
            }
            // The finished face is placed on the head's bone; compare the shapes, not where they are.
            let n = ours.positions.len() as f32;
            let mut offset = [0f32; 3];
            for (a, b) in ours.positions.iter().zip(&theirs.positions) {
                for k in 0..3 {
                    offset[k] += (a[k] - b[k]) / n;
                }
            }
            let far = |(a, b): (&[f32; 3], &[f32; 3])| (0..3).map(|k| (a[k] - b[k] - offset[k]).powi(2)).sum::<f32>().sqrt();
            let worst = ours.positions.iter().zip(&theirs.positions).map(far).fold(0f32, f32::max);
            let who = format!("{} ({race}, {})", npc.editor_id().unwrap_or_default(), part.editor_id);
            found.entry(format!("{} {:?}", if config[0] & 1 == 1 { "female" } else { "male" }, part.kind)).or_default().push((worst, who));
        }
    }
    for (kind, mut list) in found {
        list.sort_by(|a, b| a.0.total_cmp(&b.0));
        let at = |share: usize| list[(list.len() * share / 100).min(list.len() - 1)].0;
        println!("{kind}: {} parts, worst vertex off by {:.3} (half of them), {:.3} (95%), {:.3} at most: {}", list.len(), at(50), at(95), at(100), list[list.len() - 1].1);
    }
    Ok(())
}
