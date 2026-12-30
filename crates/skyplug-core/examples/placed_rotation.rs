//! Which order a placed thing's three turns go in, measured on the game's own object LOD: the distant copies of the rocks and houses
//! are the same models with the turns already worked in.
//!
//!     cargo run --release --example placed_rotation -- "<Data>" 10000 7000
use std::collections::HashMap;
use std::path::Path;

use skyplug_core::assets::AssetResolver;
use skyplug_core::nif::{self, Transform};
use skyplug_core::records::PluginFile;
use skyplug_core::world::{World, cell_of, tamriel};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let data = Path::new(&args[0]);
    let (x, y): (f32, f32) = (args[1].parse()?, args[2].parse()?);
    let archives = std::fs::read_dir(data)?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "bsa") && p.file_name().unwrap().to_string_lossy().starts_with("Skyrim - "));
    let assets = AssetResolver::new(data, archives);
    // The LOD files hold four cells a side, named by their south-west one.
    let (cx, cy) = cell_of(x, y);
    let (bx, by) = (cx.div_euclid(4) * 4, cy.div_euclid(4) * 4);
    let file = assets.read_asset(&format!("meshes/terrain/tamriel/objects/tamriel.4.{bx}.{by}.bto"))?.expect("no LOD file there");
    let lod = nif::parse(&file)?;
    let mut grid: HashMap<[i32; 3], Vec<[f32; 3]>> = HashMap::new();
    let cell = |p: [f32; 3]| p.map(|v| (v / 32.0).floor() as i32);
    let (lo, hi) = lod.bounds().unwrap();
    println!("LOD {bx},{by}: {} meshes, {lo:?} to {hi:?}", lod.meshes.len());
    // Kept from the block's corner.
    let origin = [bx as f32 * 4096.0, by as f32 * 4096.0, 0.0];
    for p in lod.meshes.iter().flat_map(|m| &m.positions) {
        let p = if lo[0] < -1.0 || hi[0] > 16500.0 { *p } else { [p[0] + origin[0], p[1] + origin[1], p[2]] };
        grid.entry(cell(p)).or_default().push(p);
    }
    let mut lods: HashMap<u32, String> = HashMap::new();
    for r in PluginFile::open(data.join("Skyrim.esm"))?.records(b"STAT")?.records {
        if let Some(m) = r.subrecords().find(|s| s.is(b"MNAM")).map(|s| s.string()).filter(|m| !m.is_empty()) {
            lods.insert(r.form_id, format!("meshes/{m}"));
        }
    }
    let area = World::open(data, &["Skyrim.esm".to_string()]).area(&tamriel(), [(bx as f32 + 1.5) * 4096.0, (by as f32 + 1.5) * 4096.0], 2);
    let axis = |k: usize, a: f32| {
        let mut turn = [0.0; 3];
        turn[k] = a;
        Transform { r: skyplug_core::world::rotation(turn), ..Transform::IDENT }
    };
    // The area only keeps the finished rotation: read the turns again.
    let mut turns: HashMap<u32, [f32; 3]> = HashMap::new();
    PluginFile::open(data.join("Skyrim.esm"))?.records_within(b"WRLD", &[b"REFR"], |_, r| {
        if let Some(s) = r.subrecords().find(|s| s.is(b"DATA")) {
            turns.insert(r.form_id, [12, 16, 20].map(|o| f32::from_le_bytes(s.data[o..o + 4].try_into().unwrap())));
        }
    })?;
    let mut miss: HashMap<[usize; 3], (f32, usize)> = HashMap::new();
    let mut used = 0;
    for t in &area.things {
        let (Some(model), Some(turn)) = (lods.get(&t.base.id), turns.get(&t.key.id)) else { continue };
        if turn.iter().filter(|a| a.sin().abs() > 0.25).count() < 2 {
            continue;
        }
        let Some(bytes) = assets.read_asset(model)? else { continue };
        let Ok(n) = nif::parse(&bytes) else { continue };
        let points: Vec<[f32; 3]> = n.meshes.iter().flat_map(|m| m.positions.iter().copied()).collect();
        let score = |order: [usize; 3]| {
            let r = axis(order[0], turn[order[0]]).then(&axis(order[1], turn[order[1]])).then(&axis(order[2], turn[order[2]])).r;
            let at = Transform { r, ..t.at };
            let far: f32 = points
                .iter()
                .map(|p| {
                    let p = at.point(*p);
                    let c = cell(p);
                    let mut best = 32.0f32;
                    for d in 0..27 {
                        for q in grid.get(&[c[0] + d % 3 - 1, c[1] + d / 3 % 3 - 1, c[2] + d / 9 - 1]).into_iter().flatten() {
                            best = best.min((0..3).map(|k| (p[k] - q[k]).powi(2)).sum::<f32>().sqrt());
                        }
                    }
                    best
                })
                .sum();
            far / points.len() as f32
        };
        let orders = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
        let scores = orders.map(score);
        // One that fits in none of them has no LOD here.
        if scores.iter().all(|s| *s > 4.0) {
            continue;
        }
        used += 1;
        for (o, s) in orders.iter().zip(scores) {
            let m = miss.entry(*o).or_default();
            m.0 += s;
            m.1 += usize::from(s < 2.0);
        }
    }
    println!("{used} things with two turns or more");
    let mut miss: Vec<_> = miss.into_iter().collect();
    miss.sort_by(|a, b| a.1.0.total_cmp(&b.1.0));
    for (order, (sum, exact)) in miss {
        println!("  {} then {} then {} (as a product): off by {:.2} on average, {exact} fit", ["x", "y", "z"][order[0]], ["x", "y", "z"][order[1]], ["x", "y", "z"][order[2]], sum / used.max(1) as f32);
    }
    Ok(())
}
