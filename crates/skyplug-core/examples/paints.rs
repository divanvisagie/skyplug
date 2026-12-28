//! The body paint an install's packs offer, how many layers RaceMenu has, and the paint of a save's character:
//! `cargo run --example paints -- <Data> <Plugins.txt> [save.ess]`. With a folder after the save, a copy of the save painted with the first
//! design of each area is put in that folder; the save's own folder is only read.

use std::path::{Path, PathBuf};

use skyplug_core::paint::{self, Area, Overlay};
use skyplug_core::{Edition, GamePaths, assets::AssetResolver, paintpacks};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let data = PathBuf::from(&args[0]);
    let saves = args.get(2).and_then(|s| Path::new(s).parent()).unwrap_or(Path::new("/nowhere"));
    let game = data.parent().unwrap_or(&data).to_path_buf();
    let paths = GamePaths { data_dir: data.clone(), plugins_txt: args[1].clone().into(), ccc_path: game.join("Skyrim.ccc"), saves_dir: saves.into(), edition: Edition::Gog, prefix: None };
    let resolver = AssetResolver::for_game(&paths)?;
    let start = std::time::Instant::now();
    let designs = paintpacks::designs(&resolver);
    println!("{} designs in {:?}; layers {:?}", designs.len(), start.elapsed(), paint::read_layer_counts(&data));
    for area in Area::ALL {
        let of: Vec<_> = designs.iter().filter(|d| d.area == area).collect();
        println!("{area:?}: {}, {} without their texture", of.len(), of.iter().filter(|d| !d.found).count());
        for d in of.iter().filter(|d| !d.found).chain(of.iter()).take(6) {
            println!("  {} [{}] {}", d.name, d.script, d.texture);
        }
    }
    let Some(save) = args.get(2).map(Path::new) else { return Ok(()) };
    for female in [true, false] {
        println!("female {female}: {:?}", paint::read_overlays_from_file(save, female)?);
    }
    if let Some(dir) = args.get(3).map(Path::new) {
        std::fs::create_dir_all(dir)?;
        let name = save.file_name().unwrap_or_default();
        std::fs::copy(save, dir.join(name))?;
        std::fs::copy(save.with_extension("skse"), dir.join(name).with_extension("skse"))?;
        let first = |area| designs.iter().find(|d| d.area == area && d.found);
        let wanted: Vec<Overlay> = Area::ALL.into_iter().filter_map(|area| Some(Overlay { area, layer: 0, texture: first(area)?.texture.clone(), colour: Some([60, 20, 105]), alpha: 0.8 })).collect();
        println!("{}", paint::save_painted_copy(&dir.join(name), true, &wanted)?.display());
    }
    Ok(())
}
