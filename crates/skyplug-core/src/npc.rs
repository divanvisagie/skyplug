//! The load order's non-player characters: who there is, and how one looks and dresses, read from the `NPC_` records.
//!
//! The looks come out as the same [`Face`] and [`TintLayer`]s a save gives for the player, so what draws one draws the other. A
//! record holds only what differs from the race: head parts it doesn't name are the race's own. A character made from a template
//! takes its looks or its clothes from it (`TPLT`, with flags in `ACBS` saying which).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};

use crate::armour::{FormKey, parse_strings};
use crate::assets::AssetResolver;
use crate::face::Face;
use crate::hair::HairCatalog;
use crate::outfit::{Outfit, WornItem};
use crate::paint::TintLayer;
use crate::records::{PluginFile, Record};

/// `ACBS`: the character is a woman.
const FEMALE: u32 = 0x1;
/// `ACBS` template flags: the looks, and the clothes, are the template's.
const USE_TRAITS: u16 = 0x1;
const USE_INVENTORY: u16 = 0x100;
/// How many templates or lists inside lists are followed.
const MAX_DEPTH: usize = 16;

/// A character, for a list to choose from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NpcEntry {
    pub key: FormKey,
    pub editor_id: String,
    /// The in-game name, if it could be read.
    pub name: Option<String>,
    /// The plugin whose version of the record the load order ends up with.
    pub plugin: String,
}

/// How a character looks and what they wear.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NpcLook {
    pub female: bool,
    pub face: Face,
    /// 0 to 100.
    pub weight: f32,
    pub tints: Vec<TintLayer>,
    /// The outfit, and the first weapon carried.
    pub outfit: Outfit,
    /// What of it isn't the record's own, or is a guess.
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default)]
struct Npc {
    editor_id: String,
    name: Option<Text>,
    plugin: String,
    flags: u32,
    template_flags: u16,
    template: Option<FormKey>,
    race: Option<FormKey>,
    parts: Vec<FormKey>,
    hair_colour: Option<FormKey>,
    skin_texture: Option<FormKey>,
    skin: [u8; 3],
    sliders: Vec<f32>,
    presets: Vec<i32>,
    weight: f32,
    tints: Vec<TintLayer>,
    outfit: Option<FormKey>,
    carried: Vec<FormKey>,
}

#[derive(Debug, Clone)]
enum Text {
    Inline(String),
    /// The number of a string in the plugin's table.
    Id(u32),
}

#[derive(Debug, Clone, Default)]
struct Race {
    editor_id: String,
    male: Vec<FormKey>,
    female: Vec<FormKey>,
}

#[derive(Debug, Default)]
pub struct NpcCatalog {
    npcs: HashMap<FormKey, Npc>,
    /// In the order first seen (load order).
    order: Vec<FormKey>,
    races: HashMap<FormKey, Race>,
    /// Outfits and levelled lists, both as what they list.
    lists: HashMap<FormKey, Vec<FormKey>>,
    weapons: HashSet<FormKey>,
    problems: Vec<String>,
}

impl NpcCatalog {
    /// Read the characters of `plugins`, given in load order.
    pub fn new(plugins: &[PluginFile]) -> Self {
        let mut c = NpcCatalog::default();
        for plugin in plugins {
            for label in [b"NPC_", b"RACE", b"OTFT", b"LVLI", b"WEAP"] {
                if !plugin.has_group(label) {
                    continue;
                }
                match plugin.records(label) {
                    Ok(list) => {
                        c.problems.extend(list.problems.iter().map(|p| format!("{}: {p}", plugin.name)));
                        list.records.iter().for_each(|r| c.take(plugin, label, r));
                    }
                    Err(e) => c.problems.push(format!("{}: {e:#}", plugin.name)),
                }
            }
        }
        c
    }

    fn take(&mut self, plugin: &PluginFile, label: &[u8; 4], r: &Record) {
        let key = key_of(plugin, r.form_id);
        match label {
            b"NPC_" => {
                if self.npcs.insert(key.clone(), read_npc(plugin, r)).is_none() {
                    self.order.push(key);
                }
            }
            b"RACE" => {
                self.races.insert(key, read_race(plugin, r));
            }
            b"WEAP" => {
                self.weapons.insert(key);
            }
            _ => {
                let mut items = Vec::new();
                for s in r.subrecords() {
                    match &s.kind {
                        b"INAM" if label == b"OTFT" => items.extend(s.data.chunks_exact(4).map(|c| key_of(plugin, u32::from_le_bytes(c.try_into().unwrap())))),
                        b"LVLO" if s.data.len() >= 8 => items.push(key_of(plugin, u32::from_le_bytes(s.data[4..8].try_into().unwrap()))),
                        _ => {}
                    }
                }
                self.lists.insert(key, items);
            }
        }
    }

    /// Open the plugins named in `load_order` (lowest first) from `data_dir`; ones that can't be read are reported in
    /// [`Self::problems`].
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
        let mut c = Self::new(&plugins);
        problems.append(&mut c.problems);
        c.problems = problems;
        c
    }

    /// The characters of an install: of its enabled plugins, in load order.
    pub fn for_game(paths: &crate::GamePaths) -> Result<Self> {
        let mut enabled: Vec<_> = paths.plugin_status()?.into_iter().filter(|p| p.state == crate::plugins::State::Enabled).collect();
        enabled.sort_by_key(|p| p.load_order);
        let names: Vec<String> = enabled.into_iter().map(|p| p.name).collect();
        Ok(Self::open(&paths.data_dir, &names))
    }

    pub fn problems(&self) -> &[String] {
        &self.problems
    }

    /// Everyone, in load order, with the names of plugins that keep them in string tables read through `resolver` (in English).
    pub fn all(&self, resolver: Option<&AssetResolver>) -> Vec<NpcEntry> {
        let mut tables: HashMap<&str, Option<HashMap<u32, String>>> = HashMap::new();
        let mut entries = Vec::with_capacity(self.order.len());
        for key in &self.order {
            let npc = &self.npcs[key];
            let name = match &npc.name {
                Some(Text::Inline(t)) => Some(t.clone()),
                Some(Text::Id(id)) => tables
                    .entry(&npc.plugin)
                    .or_insert_with(|| {
                        let stem = npc.plugin.rsplit_once('.').map_or(npc.plugin.as_str(), |(s, _)| s);
                        parse_strings(&resolver?.read_asset(&format!("strings/{stem}_english.strings")).ok().flatten()?)
                    })
                    .as_ref()
                    .and_then(|t| t.get(id).cloned()),
                None => None,
            };
            // A string's number left where text should be isn't a name.
            let name = name.filter(|n| !n.is_empty() && !n.chars().any(char::is_control));
            entries.push(NpcEntry { key: key.clone(), editor_id: npc.editor_id.clone(), name, plugin: npc.plugin.clone() });
        }
        entries
    }

    /// How a character looks and dresses. `heads` says what kind each head part is, so the race's own fill the gaps.
    pub fn look(&self, key: &FormKey, heads: &HairCatalog) -> Result<NpcLook> {
        let mut notes = Vec::new();
        let traits = self.behind(key, USE_TRAITS, "looks", &mut notes)?;
        let clothes = self.behind(key, USE_INVENTORY, "clothes", &mut notes)?;
        let race = traits.race.as_ref().and_then(|r| self.races.get(r)).context("the character's race isn't in the load order")?;
        let female = traits.flags & FEMALE != 0;
        let kind = |k: &FormKey| heads.find(k).map(|p| p.kind);
        let mut parts: Vec<FormKey> = Vec::new();
        for p in &traits.parts {
            if !parts.contains(p) {
                parts.push(p.clone());
            }
        }
        for p in if female { &race.female } else { &race.male } {
            if kind(p).is_some() && !parts.iter().any(|own| kind(own) == kind(p)) {
                parts.push(p.clone());
            }
        }
        let mut outfit = Outfit::default();
        let mut picked = false;
        for item in clothes.outfit.iter().flat_map(|o| self.lists.get(o)).flatten() {
            if let Some(key) = self.first_of(item, 0, &mut picked) {
                outfit.worn.push(WornItem { key, left: false });
            }
        }
        if picked {
            notes.push("Part of the outfit is chosen by the game from a list; the first of each list is shown".into());
        }
        outfit.worn.extend(clothes.carried.iter().find(|k| self.weapons.contains(k)).map(|k| WornItem { key: k.clone(), left: false }));
        let face = Face {
            race: race.editor_id.clone(),
            hair_colour: traits.hair_colour.clone(),
            skin_tone: traits.skin,
            skin_texture: traits.skin_texture.clone(),
            parts,
            sliders: traits.sliders.clone(),
            presets: traits.presets.clone(),
        };
        Ok(NpcLook { female, face, weight: traits.weight, tints: traits.tints.iter().filter(|t| t.strength > 0.0).cloned().collect(), outfit, notes })
    }

    /// The record that says this about a character: their own, or the template's it uses for it.
    fn behind(&self, key: &FormKey, flag: u16, what: &str, notes: &mut Vec<String>) -> Result<&Npc> {
        let mut npc = self.npcs.get(key).context("no such character in the load order")?;
        for _ in 0..MAX_DEPTH {
            if npc.template_flags & flag == 0 {
                break;
            }
            let Some(template) = &npc.template else { break };
            match self.npcs.get(template) {
                Some(next) => npc = next,
                None => {
                    notes.push(format!("The game picks the {what} from a list of characters, so the record's own are shown"));
                    break;
                }
            }
        }
        if !std::ptr::eq(npc, &self.npcs[key]) {
            notes.push(format!("The {what} are {}'s, the template", npc.editor_id));
        }
        Ok(npc)
    }

    /// The item itself, or the first in a levelled list.
    fn first_of(&self, item: &FormKey, depth: usize, picked: &mut bool) -> Option<FormKey> {
        let Some(list) = self.lists.get(item) else { return Some(item.clone()) };
        *picked = true;
        if depth == MAX_DEPTH {
            return None;
        }
        list.iter().find_map(|i| self.first_of(i, depth + 1, picked))
    }
}

fn key_of(plugin: &PluginFile, form: u32) -> FormKey {
    let (plugin, id) = plugin.resolve(form);
    FormKey { plugin, id }
}

fn read_npc(plugin: &PluginFile, r: &Record) -> Npc {
    let mut n = Npc { plugin: plugin.name.clone(), weight: 100.0, skin: [128; 3], ..Npc::default() };
    let key = |b: &[u8]| Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?)).filter(|f| *f != 0).map(|f| key_of(plugin, f));
    let floats = |b: &[u8]| b.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect::<Vec<_>>();
    for s in r.subrecords() {
        match &s.kind {
            b"EDID" => n.editor_id = s.string(),
            b"FULL" if plugin.is_localized() => n.name = s.u32().map(Text::Id),
            b"FULL" => n.name = Some(Text::Inline(s.string())),
            b"ACBS" if s.data.len() >= 20 => {
                n.flags = s.u32().unwrap_or(0);
                n.template_flags = u16::from_le_bytes([s.data[18], s.data[19]]);
            }
            b"TPLT" => n.template = key(s.data),
            b"RNAM" => n.race = key(s.data),
            b"PNAM" => n.parts.extend(key(s.data)),
            b"HCLF" => n.hair_colour = key(s.data),
            b"FTST" => n.skin_texture = key(s.data),
            b"DOFT" => n.outfit = key(s.data),
            b"CNTO" => n.carried.extend(key(s.data)),
            b"NAM7" => n.weight = floats(s.data).first().copied().unwrap_or(100.0),
            b"NAM9" => n.sliders = floats(s.data),
            b"NAMA" => n.presets = s.data.chunks_exact(4).map(|c| i32::from_le_bytes(c.try_into().unwrap())).collect(),
            b"QNAM" => {
                if let [r, g, b, ..] = floats(s.data)[..] {
                    n.skin = [r, g, b].map(|c| (c * 255.0).round().clamp(0.0, 255.0) as u8);
                }
            }
            // A layer is four subrecords: its mask's number, then colour and strength in hundredths.
            b"TINI" if s.data.len() >= 2 => n.tints.push(TintLayer { index: u16::from_le_bytes([s.data[0], s.data[1]]), colour: [0; 3], strength: 0.0, texture: None }),
            b"TINC" if s.data.len() >= 3 => {
                if let Some(t) = n.tints.last_mut() {
                    t.colour = [s.data[0], s.data[1], s.data[2]];
                }
            }
            b"TINV" => {
                if let (Some(t), Some(v)) = (n.tints.last_mut(), s.u32()) {
                    t.strength = (v as f32 / 100.0).min(1.0);
                }
            }
            _ => {}
        }
    }
    n
}

/// A race's own head parts: `HEAD` after the `MNAM` or `FNAM` that says whose.
fn read_race(plugin: &PluginFile, r: &Record) -> Race {
    let mut race = Race { editor_id: r.editor_id().unwrap_or_default(), ..Race::default() };
    let mut woman = false;
    for s in r.subrecords() {
        match &s.kind {
            b"MNAM" => woman = false,
            b"FNAM" => woman = true,
            b"HEAD" => {
                let part = s.u32().filter(|f| *f != 0).map(|f| key_of(plugin, f));
                if woman { &mut race.female } else { &mut race.male }.extend(part);
            }
            _ => {}
        }
    }
    race
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bsa::tests::temp_dir;
    use crate::records::tests::{group as records_group, plugin, record as records_record, sub, write, zstr};

    /// A record of subrecords already put together, and a group of records already put together.
    fn record(kind: &[u8; 4], form: u32, _flags: u32, body: &[u8]) -> Vec<u8> {
        records_record(kind, form, &[body.to_vec()], false)
    }

    fn group(label: &[u8; 4], records: &[u8]) -> Vec<u8> {
        records_group(label, &[records.to_vec()])
    }

    fn id(n: u32) -> Vec<u8> {
        n.to_le_bytes().to_vec()
    }

    fn acbs(flags: u32, template: u16) -> Vec<u8> {
        let mut b = vec![0u8; 24];
        b[..4].copy_from_slice(&flags.to_le_bytes());
        b[18..20].copy_from_slice(&template.to_le_bytes());
        b
    }

    fn head_part(form: u32, name: &str, kind: u32) -> Vec<u8> {
        record(b"HDPT", form, 0, &[sub(b"EDID", &zstr(name)), sub(b"PNAM", &id(kind))].concat())
    }

    #[test]
    fn a_character_has_their_own_parts_and_the_races_for_the_rest_and_a_template_gives_looks_only() {
        let dir = temp_dir("npc_look");
        let race = [sub(b"EDID", &zstr("BretonRace")), sub(b"MNAM", &[]), sub(b"HEAD", &id(0x10)), sub(b"FNAM", &[]), sub(b"HEAD", &id(0x11)), sub(b"HEAD", &id(0x12))].concat();
        let her = [
            sub(b"EDID", &zstr("Her")), sub(b"ACBS", &acbs(FEMALE, 0)), sub(b"RNAM", &id(0x30)), sub(b"FULL", &zstr("Maerin")), sub(b"PNAM", &id(0x13)), sub(b"PNAM", &id(0x13)),
            sub(b"NAM7", &40f32.to_le_bytes()), sub(b"DOFT", &id(0x40)), sub(b"CNTO", &[id(0x51), id(1)].concat()),
            sub(b"QNAM", &[1f32, 0.5, 0.0].iter().flat_map(|f| f.to_le_bytes()).collect::<Vec<_>>()),
            sub(b"TINI", &[23, 0]), sub(b"TINC", &[80, 9, 1, 0]), sub(b"TINV", &id(58)), sub(b"TINI", &[24, 0]), sub(b"TINC", &[1, 1, 1, 0]), sub(b"TINV", &id(0)),
        ].concat();
        let copy = [sub(b"EDID", &zstr("Copy")), sub(b"ACBS", &acbs(0, USE_TRAITS)), sub(b"TPLT", &id(0x20)), sub(b"DOFT", &id(0x40))].concat();
        let list = [sub(b"LVLO", &[id(1), id(0x50), id(1)].concat()), sub(b"LVLO", &[id(1), id(0x52), id(1)].concat())].concat();
        let bytes = plugin(0, &[], &[
            group(b"HDPT", &[head_part(0x10, "HeadM", 1), head_part(0x11, "HeadF", 1), head_part(0x12, "HairF", 3), head_part(0x13, "Braids", 3)].concat()),
            group(b"RACE", &record(b"RACE", 0x30, 0, &race)),
            group(b"NPC_", &[record(b"NPC_", 0x20, 0, &her), record(b"NPC_", 0x21, 0, &copy)].concat()),
            group(b"OTFT", &record(b"OTFT", 0x40, 0, &sub(b"INAM", &[id(0x53), id(0x41)].concat()))),
            group(b"LVLI", &record(b"LVLI", 0x41, 0, &list)),
            group(b"WEAP", &record(b"WEAP", 0x51, 0, &sub(b"EDID", &zstr("Bow")))),
        ]);
        write(&dir, "A.esp", &bytes);
        let order = ["A.esp".to_string()];
        let (npcs, heads) = (NpcCatalog::open(&dir, &order), HairCatalog::open(&dir, &order));
        let key = |id| FormKey { plugin: "a.esp".into(), id };
        assert_eq!(npcs.all(None)[0], NpcEntry { key: key(0x20), editor_id: "Her".into(), name: Some("Maerin".into()), plugin: "A.esp".into() });
        let look = npcs.look(&key(0x20), &heads).unwrap();
        assert_eq!(look.face.parts, [key(0x13), key(0x11)], "her hair, and the race's head");
        assert_eq!((look.female, look.weight, look.face.skin_tone, look.face.race.as_str()), (true, 40.0, [255, 128, 0], "BretonRace"));
        assert_eq!(look.tints, [TintLayer { index: 23, colour: [80, 9, 1], strength: 0.58, texture: None }]);
        let worn: Vec<u32> = look.outfit.worn.iter().map(|w| w.key.id).collect();
        assert_eq!(worn, [0x53, 0x50, 0x51], "the armour, the list's first, and the weapon");
        let copy = npcs.look(&key(0x21), &heads).unwrap();
        assert_eq!(copy.face, look.face);
        assert_eq!(copy.outfit.worn.len(), 2, "the clothes are their own");
        assert!(npcs.look(&key(0x99), &heads).is_err());
    }
}
