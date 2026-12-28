//! Finds characters by name in an install and says how each looks and what they wear. Reads only.
//!
//! cargo run --release --example npc -- "<Data folder>" "<Plugins.txt>" maerin
use anyhow::{Context, Result};
use skyplug_core::{hair::HairCatalog, npc::NpcCatalog};

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let (data, list, name) = (args.next().context("give Data")?, args.next().context("give Plugins.txt")?, args.next().context("give a name")?.to_lowercase());
    let text = std::fs::read(&list)?;
    let mut order: Vec<String> = ["Skyrim.esm", "Update.esm", "Dawnguard.esm", "HearthFires.esm", "Dragonborn.esm"].map(String::from).to_vec();
    order.extend(String::from_utf8_lossy(&text).lines().filter_map(|l| l.strip_prefix('*')).map(|l| l.trim().to_string()));
    let t = std::time::Instant::now();
    let npcs = NpcCatalog::open(data.as_ref(), &order);
    println!("{} characters in {:?}", npcs.all(None).len(), t.elapsed());
    let t = std::time::Instant::now();
    let heads = HairCatalog::open(data.as_ref(), &order);
    println!("head parts in {:?}; {} problems", t.elapsed(), npcs.problems().len());
    for n in npcs.all(None).iter().filter(|n| n.editor_id.to_lowercase().contains(&name) || n.name.as_ref().is_some_and(|t| t.to_lowercase().contains(&name))) {
        println!("{n:?}\n{:#?}", npcs.look(&n.key, &heads)?);
    }
    let failed = npcs.all(None).iter().filter_map(|n| npcs.look(&n.key, &heads).err().map(|e| format!("{} {e:#}", n.editor_id))).collect::<Vec<_>>();
    println!("can't be read: {} {:?}", failed.len(), &failed[..failed.len().min(5)]);
    Ok(())
}
