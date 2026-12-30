//! The land and what stands on it, as the game puts it together from the load order: the last plugin that changes a thing has it.
//!
//! Reads one stretch of one world at a time ([`World::area`]), and the names on its map ([`World::map_markers`]). People, grass, effects and
//! what a script switches on aren't here. Only reading.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use anyhow::Result;

use crate::armour::{AltRef, AltTexture, FormKey, read_alt_refs, read_texture_set};
use crate::assets::AssetResolver;
use crate::nif::Transform;
use crate::npc::{Tables, Text};
use crate::records::{GroupHead, PluginFile, Record};

/// How wide a cell is, in game units.
pub const CELL: f32 = 4096.0;
/// Points along one side of a cell's land, the shared ones on both edges counted.
pub const SIDE: usize = 33;
/// Between two of them.
pub const STEP: f32 = CELL / (SIDE as f32 - 1.0);

const DELETED: u32 = 0x20;
const INITIALLY_DISABLED: u32 = 0x800;
/// On a `STAT` or an `ACTI`: only the editor shows it.
const MARKER: u32 = 0x0080_0000;
/// The base of a mark on the map.
const MAP_MARKER: u32 = 0x10;
/// Groups: a world's children, a block of cells, a sub-block, a cell's children.
const WORLD: u32 = 1;
const BLOCK: u32 = 4;
const SUB_BLOCK: u32 = 5;
const CELL_CHILDREN: u32 = 6;

/// The records a placed thing can be of that have a model to draw.
const BASES: [&[u8; 4]; 19] = [
    b"STAT", b"TREE", b"FLOR", b"ACTI", b"FURN", b"CONT", b"MSTT", b"DOOR", b"LIGH", b"MISC", b"BOOK", b"INGR", b"ALCH", b"AMMO", b"SLGM", b"SCRL", b"KEYM", b"APPA", b"TACT",
];

/// Skyrim itself.
pub fn tamriel() -> FormKey {
    FormKey { plugin: "skyrim.esm".into(), id: 0x3C }
}

/// The rotation of a placed thing (`DATA`: turns about x, y and z, in radians, clockwise seen from the positive end), as a matrix.
pub fn rotation(turn: [f32; 3]) -> [[f32; 3]; 3] {
    let [(sx, cx), (sy, cy), (sz, cz)] = turn.map(|a| (-a).sin_cos());
    let x = Transform { r: [[1.0, 0.0, 0.0], [0.0, cx, -sx], [0.0, sx, cx]], ..Transform::IDENT };
    let y = Transform { r: [[cy, 0.0, sy], [0.0, 1.0, 0.0], [-sy, 0.0, cy]], ..Transform::IDENT };
    let z = Transform { r: [[cz, -sz, 0.0], [sz, cz, 0.0], [0.0, 0.0, 1.0]], ..Transform::IDENT };
    // About z first, then y, then x: checked against the game's own object LOD, see `examples/placed_rotation.rs`.
    x.then(&y).then(&z).r
}

/// The three turns that [`rotation`] makes this matrix of, for writing a `DATA`.
pub fn turns(r: &[[f32; 3]; 3]) -> [f32; 3] {
    let y = r[0][2].clamp(-1.0, 1.0).asin();
    // Turned a quarter about y, x and z do the same: leave it all to z.
    let (x, z) = if r[0][2].abs() < 0.99999 { ((-r[1][2]).atan2(r[2][2]), (-r[0][1]).atan2(r[0][0])) } else { (0.0, r[1][0].atan2(r[1][1])) };
    [-x, -y, -z].map(|a| if a == 0.0 { 0.0 } else { a })
}

/// The cell a place is in.
pub fn cell_of(x: f32, y: f32) -> (i32, i32) {
    ((x / CELL).floor() as i32, (y / CELL).floor() as i32)
}

/// What a placed thing is made from.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Base {
    pub kind: [u8; 4],
    pub editor_id: String,
    /// As a game path ([`crate::assets::normalize`]); empty for what has none.
    pub model: String,
    /// Other textures than the model's own, for [`crate::armour::apply_alternate_textures`].
    pub swaps: Vec<AltTexture>,
    pub marker: bool,
}

/// One thing standing in the world.
#[derive(Debug, Clone)]
pub struct Placed {
    pub key: FormKey,
    pub base: FormKey,
    pub at: Transform,
    /// The last plugin that changes it.
    pub plugin: String,
}

/// The land of one cell: heights, normals and the shading painted on it, row by row from the south-west corner.
#[derive(Debug, Clone)]
pub struct Land {
    pub heights: Vec<f32>,
    /// Empty where the plugin gives none, like `colors`.
    pub normals: Vec<[f32; 3]>,
    pub colors: Vec<[u8; 3]>,
    pub plugin: String,
}

/// A stretch of a world.
#[derive(Debug, Default)]
pub struct Area {
    /// By cell, x and y.
    pub land: BTreeMap<(i32, i32), Land>,
    /// The height of the water in the cells that have some above their lowest ground.
    pub water: BTreeMap<(i32, i32), f32>,
    pub things: Vec<Placed>,
    pub bases: HashMap<FormKey, Base>,
    pub problems: Vec<String>,
}

/// A mark on the map.
#[derive(Debug, Clone)]
pub struct MapMarker {
    pub name: String,
    pub at: [f32; 3],
    pub plugin: String,
}

/// The plugins of a load order, opened.
pub struct World {
    plugins: Vec<PluginFile>,
    pub problems: Vec<String>,
}

struct Reference {
    placed: Placed,
    disabled: bool,
    /// On with another reference, or, with `true`, off with it.
    parent: Option<(FormKey, bool)>,
}

fn key_of(plugin: &PluginFile, form: u32) -> FormKey {
    let (plugin, id) = plugin.resolve(form);
    FormKey { plugin, id }
}

fn floats<const N: usize>(b: &[u8]) -> Option<[f32; N]> {
    let mut out = [0f32; N];
    for (o, c) in out.iter_mut().zip(b.get(..N * 4)?.chunks_exact(4)) {
        *o = f32::from_le_bytes(c.try_into().unwrap());
    }
    out.iter().all(|v| v.is_finite()).then_some(out)
}

impl World {
    /// Open the plugins named in `load_order` (lowest first) from `data_dir`.
    pub fn open(data_dir: &Path, load_order: &[String]) -> Self {
        let on_disk: HashMap<String, String> =
            std::fs::read_dir(data_dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).map(|n| (n.to_ascii_lowercase(), n)).collect();
        let (mut plugins, mut problems) = (Vec::new(), Vec::new());
        for real in load_order.iter().filter_map(|n| on_disk.get(&n.to_ascii_lowercase())) {
            match PluginFile::open(data_dir.join(real)) {
                Ok(p) => plugins.push(p),
                Err(e) => problems.push(format!("{real}: {e:#}")),
            }
        }
        World { plugins, problems }
    }

    /// The enabled plugins of an install.
    pub fn for_game(paths: &crate::GamePaths) -> Result<Self> {
        let mut enabled: Vec<_> = paths.plugin_status()?.into_iter().filter(|p| p.state == crate::plugins::State::Enabled).collect();
        enabled.sort_by_key(|p| p.load_order);
        let names: Vec<String> = enabled.into_iter().map(|p| p.name).collect();
        Ok(Self::open(&paths.data_dir, &names))
    }

    /// The named marks on the map of `world`, by name. Names kept in string tables are read through `resolver`, in English.
    pub fn map_markers(&self, world: &FormKey, resolver: Option<&AssetResolver>) -> Vec<MapMarker> {
        let base = FormKey { plugin: "skyrim.esm".into(), id: MAP_MARKER };
        let mut tables = Tables::default();
        let mut found: HashMap<FormKey, MapMarker> = HashMap::new();
        for plugin in &self.plugins {
            // They are always loaded, so they are in the world's own cell and not in the blocks.
            let enter = |g: GroupHead| !matches!(g.kind, BLOCK | SUB_BLOCK) && (g.kind != WORLD || key_of(plugin, u32::from_le_bytes(g.label)) == *world);
            let _ = plugin.records_in_order(b"WRLD", &[b"REFR"], enter, |_, r| {
                let mut subs = r.subrecords();
                if !subs.any(|s| s.is(b"NAME") && s.u32().is_some_and(|f| key_of(plugin, f) == base)) {
                    return;
                }
                let key = key_of(plugin, r.form_id);
                let full = r.subrecords().find(|s| s.is(b"FULL"));
                let text = full.and_then(|s| if plugin.is_localized() { s.u32().map(Text::Id) } else { Some(Text::Inline(s.string())) });
                let at = r.subrecords().find(|s| s.is(b"DATA")).and_then(|s| floats::<3>(s.data));
                match (tables.text(text.as_ref(), &plugin.name, resolver), at) {
                    (Some(name), Some(at)) if r.flags & DELETED == 0 => {
                        found.insert(key, MapMarker { name, at, plugin: plugin.name.clone() });
                    }
                    _ => {
                        found.remove(&key);
                    }
                }
            });
        }
        let mut all: Vec<MapMarker> = found.into_values().collect();
        all.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.at[0].total_cmp(&b.at[0])));
        all
    }

    /// The land of the cells within `reach` of the one `middle` is in (1: nine cells), and what stands on it.
    pub fn area(&self, world: &FormKey, middle: [f32; 2], reach: i32) -> Area {
        let (cx, cy) = cell_of(middle[0], middle[1]);
        let near = |(x, y): (i32, i32)| (x - cx).abs() <= reach && (y - cy).abs() <= reach;
        let mut area = Area::default();
        let mut found: HashMap<FormKey, Reference> = HashMap::new();
        let mut order: Vec<FormKey> = Vec::new();
        let mut water: HashMap<(i32, i32), Option<f32>> = HashMap::new();
        let mut usual_water = None;
        for plugin in &self.plugins {
            let enter = |g: GroupHead| match g.kind {
                WORLD => key_of(plugin, u32::from_le_bytes(g.label)) == *world,
                BLOCK | SUB_BLOCK => {
                    let size = if g.kind == BLOCK { 32 } else { 8 };
                    let [y, x] = [[g.label[0], g.label[1]], [g.label[2], g.label[3]]].map(|b| i32::from(i16::from_le_bytes(b)));
                    let meets = |block: i32, middle: i32| block * size <= middle + reach && (block + 1) * size > middle - reach;
                    meets(x, cx) && meets(y, cy)
                }
                _ => true,
            };
            let mut cells: HashMap<u32, (i32, i32)> = HashMap::new();
            let read = plugin.records_in_order(b"WRLD", &[b"WRLD", b"CELL", b"LAND", b"REFR"], enter, |inside, r| match &r.kind {
                b"WRLD" if key_of(plugin, r.form_id) == *world => {
                    if let Some([_, w]) = r.subrecords().find(|s| s.is(b"DNAM")).and_then(|s| floats::<2>(s.data)) {
                        usual_water = Some(w);
                    }
                }
                b"CELL" => {
                    let grid = r.subrecords().find(|s| s.is(b"XCLC")).filter(|s| s.data.len() >= 8);
                    let Some(grid) = grid.map(|s| [0, 4].map(|o| i32::from_le_bytes(s.data[o..o + 4].try_into().unwrap()))) else { return };
                    let grid = (grid[0], grid[1]);
                    cells.insert(r.form_id, grid);
                    if near(grid) {
                        let has = r.subrecords().find(|s| s.is(b"DATA")).is_some_and(|s| s.data.first().is_some_and(|f| f & 2 != 0));
                        let own = r.subrecords().find(|s| s.is(b"XCLW")).and_then(|s| floats::<1>(s.data)).map(|[w]| w).filter(|w| w.abs() < 1e6);
                        water.insert(grid, if has { own.or(Some(f32::NAN)) } else { None });
                    }
                }
                b"LAND" => {
                    let cell = inside.iter().rev().find(|g| g.kind == CELL_CHILDREN).and_then(|g| cells.get(&u32::from_le_bytes(g.label)));
                    if let Some(cell) = cell.filter(|c| near(**c)) {
                        if let Some(land) = read_land(plugin, &r) {
                            area.land.insert(*cell, land);
                        }
                    }
                }
                b"REFR" => {
                    let key = key_of(plugin, r.form_id);
                    match read_reference(plugin, &r).filter(|p| near(cell_of(p.placed.at.t[0], p.placed.at.t[1]))) {
                        Some(p) => {
                            if found.insert(key.clone(), p).is_none() {
                                order.push(key);
                            }
                        }
                        // Taken away, or moved to somewhere else.
                        None => {
                            found.remove(&key);
                        }
                    }
                }
                _ => {}
            });
            match read {
                Ok(p) => area.problems.extend(p.into_iter().map(|p| format!("{}: {p}", plugin.name))),
                Err(e) => area.problems.push(format!("{}: {e:#}", plugin.name)),
            }
        }
        for (cell, height) in water {
            let Some(height) = height.map(|w| if w.is_nan() { usual_water.unwrap_or(f32::MIN) } else { w }) else { continue };
            if area.land.get(&cell).is_some_and(|l| l.heights.iter().any(|h| *h < height)) {
                area.water.insert(cell, height);
            }
        }
        let off = |r: &Reference| {
            r.disabled || r.parent.as_ref().and_then(|(k, opposite)| found.get(k).map(|p| p.disabled != *opposite)).unwrap_or(false)
        };
        let gone: HashSet<FormKey> = found.iter().filter(|(_, r)| off(r)).map(|(k, _)| k.clone()).collect();
        let mut seen = HashSet::new();
        area.things = order.into_iter().filter(|k| !gone.contains(k) && seen.insert(k.clone())).filter_map(|k| found.remove(&k)).map(|r| r.placed).collect();
        let wanted: HashSet<FormKey> = area.things.iter().map(|t| t.base.clone()).collect();
        area.bases = self.bases(&wanted);
        area
    }

    /// Every record there is of a kind that can be put in the world, as the last plugin to change it has it, by editor id. Without the
    /// textures they swap.
    pub fn catalogue(&self) -> Vec<(FormKey, Base)> {
        let mut all: HashMap<FormKey, Base> = HashMap::new();
        for plugin in &self.plugins {
            for label in BASES.into_iter().filter(|l| plugin.has_group(l)) {
                for r in plugin.records(label).map(|l| l.records).unwrap_or_default() {
                    all.insert(key_of(plugin, r.form_id), read_base(&r));
                }
            }
        }
        let mut all: Vec<_> = all.into_iter().filter(|(_, b)| !b.editor_id.is_empty()).collect();
        all.sort_by_cached_key(|(k, b)| (b.editor_id.to_lowercase(), k.plugin.clone(), k.id));
        all
    }

    /// What these records are, for those of a kind that has a model.
    pub fn bases(&self, wanted: &HashSet<FormKey>) -> HashMap<FormKey, Base> {
        let mut out: HashMap<FormKey, Base> = HashMap::new();
        let mut swapped: HashMap<FormKey, Vec<AltRef>> = HashMap::new();
        let owners: HashSet<&str> = wanted.iter().map(|k| k.plugin.as_str()).collect();
        for plugin in &self.plugins {
            // A plugin can only change what it or one of its masters has.
            if !owners.contains(plugin.name.to_ascii_lowercase().as_str()) && !plugin.masters.iter().any(|m| owners.contains(m.to_ascii_lowercase().as_str())) {
                continue;
            }
            for label in BASES.into_iter().filter(|l| plugin.has_group(l)) {
                let Ok(list) = plugin.records(label) else { continue };
                for r in &list.records {
                    let key = key_of(plugin, r.form_id);
                    if wanted.contains(&key) {
                        let swaps = r.subrecords().find(|s| s.is(b"MODS")).map(|s| read_alt_refs(plugin, s.data)).unwrap_or_default();
                        swapped.insert(key.clone(), swaps);
                        out.insert(key, read_base(r));
                    }
                }
            }
        }
        let sets: HashSet<&FormKey> = swapped.values().flatten().map(|a| &a.set).collect();
        let mut textures: HashMap<FormKey, Vec<String>> = HashMap::new();
        for plugin in self.plugins.iter().filter(|p| !sets.is_empty() && p.has_group(b"TXST")) {
            for r in plugin.records(b"TXST").map(|l| l.records).unwrap_or_default() {
                let key = key_of(plugin, r.form_id);
                if sets.contains(&key) {
                    textures.insert(key, read_texture_set(&r));
                }
            }
        }
        for (key, swaps) in &swapped {
            if let Some(base) = out.get_mut(key) {
                base.swaps = swaps.iter().filter_map(|a| Some(AltTexture { shape: a.shape.clone(), textures: textures.get(&a.set)?.clone() })).collect();
            }
        }
        out
    }
}

fn read_base(r: &Record) -> Base {
    let mut b = Base { kind: r.kind, marker: matches!(&r.kind, b"STAT" | b"ACTI" | b"FURN") && r.flags & MARKER != 0, ..Base::default() };
    for s in r.subrecords() {
        match &s.kind {
            b"EDID" => b.editor_id = s.string(),
            // The first is the thing's own; a door or a container has no other, some records have more models further on.
            b"MODL" if b.model.is_empty() => {
                // The game goes by the last `meshes` folder in it, so some mods have a folder of their own before that.
                let path = crate::assets::normalize(&format!("meshes/{}", s.string()));
                b.model = path.rfind("\\meshes\\").map_or(path.clone(), |at| path[at + 1..].to_string());
            }
            _ => {}
        }
    }
    b
}

fn read_reference(plugin: &PluginFile, r: &Record) -> Option<Reference> {
    if r.flags & DELETED != 0 {
        return None;
    }
    let (mut base, mut at, mut parent) = (None, None, None);
    let mut scale = 1.0;
    for s in r.subrecords() {
        match &s.kind {
            b"NAME" => base = s.u32().map(|f| key_of(plugin, f)),
            b"DATA" => at = floats::<6>(s.data),
            b"XSCL" => scale = floats::<1>(s.data).map_or(1.0, |[v]| v),
            b"XESP" => parent = s.u32().map(|f| (key_of(plugin, f), s.data.get(4).is_some_and(|f| f & 1 != 0))),
            _ => {}
        }
    }
    let [x, y, z, rx, ry, rz] = at?;
    let at = Transform { t: [x, y, z], r: rotation([rx, ry, rz]), s: scale };
    let placed = Placed { key: key_of(plugin, r.form_id), base: base?, at, plugin: plugin.name.clone() };
    Some(Reference { placed, disabled: r.flags & INITIALLY_DISABLED != 0, parent })
}

fn read_land(plugin: &PluginFile, r: &Record) -> Option<Land> {
    const POINTS: usize = SIDE * SIDE;
    let sub = |kind: &[u8; 4], len: usize| r.subrecords().find(|s| s.is(kind)).map(|s| s.data).filter(|d| d.len() >= len);
    let v = sub(b"VHGT", 4 + POINTS)?;
    // Each point is the change from the one to its west; the first of a row, from the first of the row to the south.
    let [mut row] = floats::<1>(v)?;
    let mut heights = Vec::with_capacity(POINTS);
    for line in v[4..4 + POINTS].chunks_exact(SIDE) {
        row += f32::from(line[0] as i8);
        let mut h = row;
        heights.push(h * 8.0);
        for d in &line[1..] {
            h += f32::from(*d as i8);
            heights.push(h * 8.0);
        }
    }
    let triples = |d: &[u8]| d[..POINTS * 3].chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect::<Vec<_>>();
    let normals = sub(b"VNML", POINTS * 3).map(|d| triples(d).into_iter().map(|n| n.map(|c| f32::from(c as i8) / 127.0)).collect()).unwrap_or_default();
    let colors = sub(b"VCLR", POINTS * 3).map(triples).unwrap_or_default();
    Some(Land { heights, normals, colors, plugin: plugin.name.clone() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::records::tests::{plugin, record, sub, write, zstr};

    /// A group of this kind with this label.
    fn nested(kind: u32, label: [u8; 4], inside: &[Vec<u8>]) -> Vec<u8> {
        let mut g = crate::records::tests::group(&label, inside);
        g[12..16].copy_from_slice(&kind.to_le_bytes());
        g
    }

    fn data(v: [f32; 6]) -> Vec<u8> {
        sub(b"DATA", &v.iter().flat_map(|f| f.to_le_bytes()).collect::<Vec<_>>())
    }

    fn flagged(mut r: Vec<u8>, flags: u32) -> Vec<u8> {
        r[8..12].copy_from_slice(&flags.to_le_bytes());
        r
    }

    fn refr(id: u32, base: u32, at: [f32; 3]) -> Vec<u8> {
        record(b"REFR", id, &[sub(b"NAME", &base.to_le_bytes()), data([at[0], at[1], at[2], 0.0, 0.0, 0.0])], false)
    }

    /// A world 0x3C with one cell (2, 1) holding `things`, in a block and a sub-block as the game has them.
    fn world(cell: &[Vec<u8>], things: &[Vec<u8>]) -> Vec<u8> {
        let grid = sub(b"XCLC", &[2i32.to_le_bytes(), 1i32.to_le_bytes(), [0; 4]].concat());
        let cell = record(b"CELL", 0x91A2, &[vec![grid], cell.to_vec()].concat(), false);
        let inside = nested(SUB_BLOCK, [0; 4], &[cell, nested(CELL_CHILDREN, 0x91A2u32.to_le_bytes(), &[nested(9, 0x91A2u32.to_le_bytes(), things)])]);
        let children = nested(WORLD, 0x3Cu32.to_le_bytes(), &[nested(BLOCK, [0; 4], &[inside])]);
        let water = sub(b"DNAM", &[(-27000f32).to_le_bytes(), (-14000f32).to_le_bytes()].concat());
        crate::records::tests::group(b"WRLD", &[record(b"WRLD", 0x3C, &[water], false), children])
    }

    fn stat(id: u32, model: &str) -> Vec<u8> {
        let swap = [&1u32.to_le_bytes()[..], &4u32.to_le_bytes(), b"Rock", &0x60u32.to_le_bytes(), &[0; 4]].concat();
        record(b"STAT", id, &[sub(b"EDID", &zstr("Stone")), sub(b"MODL", &zstr(model)), sub(b"MODS", &swap)], false)
    }

    fn open(tag: &str, files: &[(&str, Vec<u8>)]) -> World {
        let dir = crate::bsa::tests::temp_dir(tag);
        for (name, bytes) in files {
            write(&dir, name, bytes);
        }
        World::open(&dir, &files.iter().map(|(n, _)| n.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn the_last_plugin_has_a_thing_and_can_take_it_away() {
        let here = [2.5 * CELL, 1.5 * CELL, 10.0];
        let base = plugin(0, &[], &[
            crate::records::tests::group(b"STAT", &[stat(0x50, "Mine\\meshes\\Rocks\\Stone.nif")]),
            crate::records::tests::group(b"TXST", &[record(b"TXST", 0x60, &[sub(b"TX00", &zstr("rocks\\moss.dds"))], false)]),
            world(&[], &[refr(1, 0x50, here), refr(2, 0x50, here), refr(3, 0x50, here), flagged(refr(4, 0x50, here), INITIALLY_DISABLED)]),
        ]);
        let far = [90.0 * CELL, 0.0, 0.0];
        let moved = [here[0] + 5.0, here[1], 77.0];
        let change = plugin(0, &["Skyrim.esm"], &[world(&[], &[refr(1, 0x50, moved), flagged(refr(2, 0x50, here), DELETED), refr(3, 0x50, far)])]);
        let w = open("world_last", &[("Skyrim.esm", base), ("Change.esp", change)]);
        let area = w.area(&tamriel(), [here[0], here[1]], 0);
        assert!(area.problems.is_empty(), "{:?}", area.problems);
        assert_eq!(area.things.len(), 1, "one deleted, one moved out of the area, one off until something switches it on");
        assert_eq!((area.things[0].at.t, area.things[0].plugin.as_str()), (moved, "Change.esp"));
        assert_eq!(area.bases[&area.things[0].base].model, "meshes\\rocks\\stone.nif");
        assert!(w.catalogue().iter().any(|(k, b)| *k == area.things[0].base && b.editor_id == "Stone"));
        let swaps = &area.bases[&area.things[0].base].swaps;
        assert_eq!((swaps[0].shape.as_str(), swaps[0].textures[0].as_str()), ("Rock", "textures/rocks/moss.dds"));
        assert!(w.area(&tamriel(), [far[0], far[1]], 0).things.is_empty(), "a thing is looked for in the block it is filed under");
    }

    #[test]
    fn heights_add_up_from_the_south_west_and_water_shows_only_above_the_ground() {
        let mut v = 100f32.to_le_bytes().to_vec();
        let mut deltas = vec![0i8; SIDE * SIDE];
        deltas[1] = 2; // the second point of the first row, and all after it in that row
        deltas[SIDE] = -3; // the first of the second row, and every row after it
        v.extend(deltas.iter().map(|d| *d as u8));
        v.extend([0; 3]);
        let land = record(b"LAND", 9, &[sub(b"VHGT", &v)], true);
        let has_water = |h: f32| world(&[sub(b"DATA", &[2, 0]), sub(b"XCLW", &h.to_le_bytes())], std::slice::from_ref(&land));
        let read = |tag: &str, h: f32| open(tag, &[("Skyrim.esm", plugin(0, &[], &[has_water(h)]))]).area(&tamriel(), [2.5 * CELL, 1.5 * CELL], 1);
        let area = read("world_land", 790.0);
        let l = &area.land[&(2, 1)];
        assert_eq!((l.heights[0], l.heights[1], l.heights[SIDE - 1], l.heights[SIDE], l.heights[SIDE * SIDE - 1]), (800.0, 816.0, 816.0, 776.0, 776.0));
        assert_eq!(area.water.get(&(2, 1)), Some(&790.0));
        assert!(read("world_dry", 700.0).water.is_empty());
        assert!(read("world_usual", f32::MAX).water.is_empty(), "the usual water of the world is far below");
    }

    #[test]
    fn the_turns_of_a_rotation_make_it_again() {
        for turn in [[0.0; 3], [0.3, -1.2, 2.9], [-3.0, 0.7, -0.1], [0.4, std::f32::consts::FRAC_PI_2, 1.0], [0.4, -std::f32::consts::FRAC_PI_2, 1.0]] {
            let (r, again) = (rotation(turn), rotation(turns(&rotation(turn))));
            assert!((0..9).all(|i| (r[i / 3][i % 3] - again[i / 3][i % 3]).abs() < 1e-3), "{turn:?}: {r:?} {again:?}");
        }
    }

    #[test]
    fn a_turn_about_z_is_clockwise_from_above() {
        let r = Transform { r: rotation([0.0, 0.0, std::f32::consts::FRAC_PI_2]), ..Transform::IDENT };
        let p = r.point([0.0, 1.0, 0.0]); // facing north, turned a quarter
        assert!((p[0] - 1.0).abs() < 1e-6 && p[1].abs() < 1e-6, "faces east: {p:?}");
    }
}
