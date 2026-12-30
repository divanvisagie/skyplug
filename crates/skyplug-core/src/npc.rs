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
use crate::npcstats::{Ability, Level, NpcStats, SKILL_START, Settings};
use crate::outfit::{Outfit, WornItem};
use crate::paint::TintLayer;
use crate::records::{PluginFile, Record};

/// `ACBS`: the character is a woman.
const FEMALE: u32 = 0x1;
const ESSENTIAL: u32 = 0x2;
/// The numbers are worked out from the race, the class and the level.
const AUTO: u32 = 0x10;
/// The level is a thousandth of the player's times the number.
const PLAYER_LEVEL: u32 = 0x80;
const PROTECTED: u32 = 0x800;
/// `ACBS` template flags: the looks, the level and skills, the spells and perks, and the clothes, are the template's.
const USE_TRAITS: u16 = 0x1;
const USE_STATS: u16 = 0x2;
const USE_SPELLS: u16 = 0x8;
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
    /// How tall next to their race; 1 is as tall.
    pub height: f32,
    pub tints: Vec<TintLayer>,
    /// The outfit, and the weapons carried.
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
    height: Option<f32>,
    tints: Vec<TintLayer>,
    outfit: Option<FormKey>,
    carried: Vec<FormKey>,
    level: Level,
    offsets: [i16; 3],
    class: Option<FormKey>,
    skills: [i32; 18],
    spells: Vec<FormKey>,
    perks: Vec<(FormKey, u8)>,
}

#[derive(Debug, Clone)]
pub(crate) enum Text {
    Inline(String),
    /// The number of a string in the plugin's table.
    Id(u32),
}

#[derive(Debug, Clone, Default)]
struct Race {
    editor_id: String,
    male: Vec<FormKey>,
    female: Vec<FormKey>,
    skills: [i32; 18],
    /// Health, magicka and stamina to start with.
    start: [f32; 3],
    spells: Vec<FormKey>,
}

/// A record that is only named: a class, a spell, a perk.
#[derive(Debug, Clone, Default)]
struct Named {
    editor_id: String,
    name: Option<Text>,
    plugin: String,
    kind: &'static str,
    /// A class's weights: the skills, then health, magicka and stamina.
    weights: Option<([u8; 18], [u8; 3])>,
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
    named: HashMap<FormKey, Named>,
    settings: Settings,
    problems: Vec<String>,
}

impl NpcCatalog {
    /// Read the characters of `plugins`, given in load order.
    pub fn new(plugins: &[PluginFile]) -> Self {
        let mut c = NpcCatalog::default();
        for plugin in plugins {
            for label in [b"NPC_", b"RACE", b"OTFT", b"LVLI", b"WEAP", b"CLAS", b"SPEL", b"SHOU", b"LVSP", b"PERK", b"GMST"] {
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
            b"CLAS" | b"SPEL" | b"SHOU" | b"LVSP" | b"PERK" => {
                self.named.insert(key, read_named(plugin, label, r));
            }
            b"GMST" => {
                let data = r.subrecords().find(|s| s.is(b"DATA")).and_then(|s| s.u32());
                match (r.editor_id().unwrap_or_default().to_ascii_lowercase().as_str(), data) {
                    ("iavdskillslevelup", Some(v)) => self.settings.skills = v as i32,
                    ("iavdhmslevelup", Some(v)) => self.settings.attributes = v as i32,
                    ("fnpchealthlevelbonus", Some(v)) => self.settings.health = f32::from_bits(v),
                    _ => {}
                }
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
        let mut tables = Tables::default();
        let mut entries = Vec::with_capacity(self.order.len());
        for key in &self.order {
            let npc = &self.npcs[key];
            let name = tables.text(npc.name.as_ref(), &npc.plugin, resolver);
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
        let mut weapons: Vec<&FormKey> = Vec::new();
        for w in clothes.carried.iter().filter(|k| self.weapons.contains(k)) {
            if !weapons.contains(&w) {
                weapons.push(w);
            }
        }
        outfit.worn.extend(weapons.into_iter().map(|k| WornItem { key: k.clone(), left: false }));
        let face = Face {
            race: race.editor_id.clone(),
            hair_colour: traits.hair_colour.clone(),
            skin_tone: traits.skin,
            skin_texture: traits.skin_texture.clone(),
            parts,
            sliders: traits.sliders.clone(),
            presets: traits.presets.clone(),
        };
        Ok(NpcLook { female, face, weight: traits.weight, height: traits.height.unwrap_or(1.0), tints: traits.tints.iter().filter(|t| t.strength > 0.0).cloned().collect(), outfit, notes })
    }

    /// What a character can do: their level, class, skills, spells and perks. Names are read as for [`Self::all`].
    pub fn stats(&self, key: &FormKey, resolver: Option<&AssetResolver>) -> Result<NpcStats> {
        let mut notes = Vec::new();
        let own = self.npcs.get(key).context("no such character in the load order")?;
        let traits = self.behind(key, USE_TRAITS, "race", &mut Vec::new())?;
        let numbers = self.behind(key, USE_STATS, "level and skills", &mut notes)?;
        let known = self.behind(key, USE_SPELLS, "spells and perks", &mut notes)?;
        let race = traits.race.as_ref().and_then(|r| self.races.get(r)).context("the character's race isn't in the load order")?;
        let mut tables = Tables::default();
        let class = numbers.class.as_ref().and_then(|c| self.named.get(c));
        let (skill_weights, attribute_weights) = class.and_then(|c| c.weights).unwrap_or_default();
        if class.is_none() {
            notes.push("The character's class isn't in the load order".into());
        }
        let mut ability = |key: &FormKey, rank: u8, racial: bool| {
            let n = self.named.get(key)?;
            let name = tables.text(n.name.as_ref(), &n.plugin, resolver).unwrap_or_else(|| n.editor_id.clone());
            Some(Ability { name, editor_id: n.editor_id.clone(), kind: n.kind, rank, racial })
        };
        let mut abilities: Vec<Ability> = known.spells.iter().filter_map(|s| ability(s, 0, false)).collect();
        abilities.extend(race.spells.iter().filter(|s| !known.spells.contains(s)).filter_map(|s| ability(s, 0, true)));
        let perks = known.perks.iter().filter_map(|(p, rank)| ability(p, *rank, false)).collect();
        let class = class.map(|c| tables.text(c.name.as_ref(), &c.plugin, resolver).unwrap_or_else(|| c.editor_id.clone())).unwrap_or_default();
        Ok(NpcStats {
            class,
            race: race.editor_id.clone(),
            level: numbers.level,
            auto: numbers.flags & AUTO != 0,
            essential: own.flags & ESSENTIAL != 0,
            protected: own.flags & PROTECTED != 0,
            settings: self.settings,
            start: race.start,
            race_skills: race.skills,
            skill_weights,
            attribute_weights,
            offsets: numbers.offsets,
            own_skills: numbers.skills,
            abilities,
            perks,
            notes,
        })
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

/// The string tables of the plugins that keep their text there, read as they are needed.
#[derive(Default)]
pub(crate) struct Tables(HashMap<String, Option<HashMap<u32, String>>>);

impl Tables {
    pub(crate) fn text(&mut self, text: Option<&Text>, plugin: &str, resolver: Option<&AssetResolver>) -> Option<String> {
        let text = match text? {
            Text::Inline(t) => t.clone(),
            Text::Id(id) => {
                if !self.0.contains_key(plugin) {
                    let stem = plugin.rsplit_once('.').map_or(plugin, |(s, _)| s);
                    let table = resolver.and_then(|r| r.read_asset(&format!("strings/{stem}_english.strings")).ok().flatten()).and_then(|b| parse_strings(&b));
                    self.0.insert(plugin.to_string(), table);
                }
                self.0[plugin].as_ref()?.get(id)?.clone()
            }
        };
        // A string's number left where text should be isn't a name.
        Some(text).filter(|n| !n.is_empty() && !n.chars().any(char::is_control))
    }
}

/// What the kinds of spell (`SPIT`) are called.
fn spell_kind(n: u32) -> &'static str {
    match n {
        0 => "Spell",
        1 => "Disease",
        2 => "Power",
        3 => "Lesser power",
        4 => "Ability",
        5 => "Poison",
        11 => "Voice",
        _ => "Other",
    }
}

fn read_named(plugin: &PluginFile, label: &[u8; 4], r: &Record) -> Named {
    let mut n = Named { plugin: plugin.name.clone(), ..Named::default() };
    n.kind = match label {
        b"SHOU" => "Shout",
        b"LVSP" => "One of a list",
        b"PERK" => "Perk",
        _ => "",
    };
    for s in r.subrecords() {
        match &s.kind {
            b"EDID" => n.editor_id = s.string(),
            b"FULL" if n.name.is_some() => {} // a perk's effects have text of their own
            b"FULL" if plugin.is_localized() => n.name = s.u32().map(Text::Id),
            b"FULL" => n.name = Some(Text::Inline(s.string())),
            b"SPIT" if s.data.len() >= 12 => n.kind = spell_kind(u32::from_le_bytes(s.data[8..12].try_into().unwrap())),
            b"DATA" if label == b"CLAS" && s.data.len() >= 36 => {
                n.weights = Some((s.data[6..24].try_into().unwrap(), s.data[32..35].try_into().unwrap()));
            }
            _ => {}
        }
    }
    n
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
                let at = |o: usize| u16::from_le_bytes([s.data[o], s.data[o + 1]]);
                n.level = if n.flags & PLAYER_LEVEL != 0 { Level::Player { times: f32::from(at(8)) / 1000.0, least: at(10), most: at(12) } } else { Level::Fixed(at(8)) };
                n.offsets = [s.data.get(20..22).map_or(0, |b| i16::from_le_bytes([b[0], b[1]])), at(4) as i16, at(6) as i16];
            }
            b"TPLT" => n.template = key(s.data),
            b"RNAM" => n.race = key(s.data),
            b"PNAM" => n.parts.extend(key(s.data)),
            b"HCLF" => n.hair_colour = key(s.data),
            b"FTST" => n.skin_texture = key(s.data),
            b"DOFT" => n.outfit = key(s.data),
            b"CNTO" => n.carried.extend(key(s.data)),
            b"CNAM" => n.class = key(s.data),
            b"SPLO" => n.spells.extend(key(s.data)),
            b"PRKR" => n.perks.extend(key(s.data).map(|p| (p, s.data.get(4).copied().unwrap_or(0)))),
            b"DNAM" if s.data.len() >= 36 => n.skills = std::array::from_fn(|i| i32::from(s.data[i]) + i32::from(s.data[18 + i])),
            b"NAM6" => n.height = floats(s.data).first().copied(),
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
    let mut race = Race { editor_id: r.editor_id().unwrap_or_default(), skills: [SKILL_START; 18], ..Race::default() };
    let mut woman = false;
    for s in r.subrecords() {
        match &s.kind {
            b"MNAM" => woman = false,
            b"FNAM" => woman = true,
            b"SPLO" => race.spells.extend(s.u32().map(|f| key_of(plugin, f))),
            // Seven skills (by their number among all of an actor's values, where they are 6 to 23) with a bonus each.
            b"DATA" if s.data.len() >= 48 => {
                for b in s.data[..14].chunks_exact(2).filter(|b| (6..24).contains(&b[0])) {
                    race.skills[usize::from(b[0]) - 6] += i32::from(b[1] as i8);
                }
                race.start = std::array::from_fn(|k| f32::from_le_bytes(s.data[36 + 4 * k..40 + 4 * k].try_into().unwrap()));
            }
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
            sub(b"NAM7", &40f32.to_le_bytes()), sub(b"DOFT", &id(0x40)), sub(b"CNTO", &[id(0x51), id(1)].concat()), sub(b"CNTO", &[id(0x54), id(1)].concat()), sub(b"CNTO", &[id(0x51), id(1)].concat()),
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
            group(b"WEAP", &[record(b"WEAP", 0x51, 0, &sub(b"EDID", &zstr("Bow"))), record(b"WEAP", 0x54, 0, &sub(b"EDID", &zstr("Dagger")))].concat()),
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
        assert_eq!(worn, [0x53, 0x50, 0x51, 0x54], "the armour, the list's first, and the weapons, each once");
        let copy = npcs.look(&key(0x21), &heads).unwrap();
        assert_eq!(copy.face, look.face);
        assert_eq!(copy.outfit.worn.len(), 2, "the clothes are their own");
        assert!(npcs.look(&key(0x99), &heads).is_err());
    }

    #[test]
    fn stats_come_from_the_class_the_race_and_the_record_and_from_the_template_where_it_says() {
        let dir = temp_dir("npc_stats");
        let mut race = vec![0u8; 48];
        race[..4].copy_from_slice(&[8, 10, 255, 0]); // Archery +10
        for k in 0..3 {
            race[36 + 4 * k..40 + 4 * k].copy_from_slice(&50f32.to_le_bytes());
        }
        let mut class = vec![0u8; 36];
        (class[6 + 2], class[32]) = (1, 1); // all skill points to Archery, all attribute points to health
        let mut config = acbs(AUTO | PLAYER_LEVEL | PROTECTED, 0);
        config[8..14].copy_from_slice(&[0xE8, 3, 10, 0, 80, 0]); // the player's level, 10 to 80
        config[20..22].copy_from_slice(&(-5i16).to_le_bytes());
        let mut spell = vec![0u8; 36];
        spell[8] = 4;
        let her = [sub(b"EDID", &zstr("Her")), sub(b"ACBS", &config), sub(b"RNAM", &id(0x30)), sub(b"SPLO", &id(0x61)), sub(b"PRKR", &[id(0x62), vec![2, 0, 0, 0]].concat()), sub(b"CNAM", &id(0x60))].concat();
        let copy = [sub(b"EDID", &zstr("Copy")), sub(b"ACBS", &acbs(0, USE_STATS)), sub(b"TPLT", &id(0x20)), sub(b"RNAM", &id(0x30))].concat();
        let bytes = plugin(0, &[], &[
            group(b"GMST", &record(b"GMST", 0x70, 0, &[sub(b"EDID", &zstr("iAVDSkillsLevelUp")), sub(b"DATA", &id(2))].concat())),
            group(b"CLAS", &record(b"CLAS", 0x60, 0, &[sub(b"EDID", &zstr("Archer")), sub(b"FULL", &zstr("Bow Woman")), sub(b"DATA", &class)].concat())),
            group(b"RACE", &record(b"RACE", 0x30, 0, &[sub(b"EDID", &zstr("Elf")), sub(b"SPLO", &id(0x63)), sub(b"DATA", &race)].concat())),
            group(b"NPC_", &[record(b"NPC_", 0x20, 0, &her), record(b"NPC_", 0x21, 0, &copy)].concat()),
            group(b"SPEL", &[
                record(b"SPEL", 0x61, 0, &[sub(b"EDID", &zstr("Heal")), sub(b"FULL", &zstr("Fast Healing")), sub(b"SPIT", &[0; 36])].concat()),
                record(b"SPEL", 0x63, 0, &[sub(b"EDID", &zstr("RacePower")), sub(b"SPIT", &spell)].concat()),
            ].concat()),
            group(b"PERK", &record(b"PERK", 0x62, 0, &[sub(b"EDID", &zstr("Overdraw")), sub(b"FULL", &zstr("Overdraw"))].concat())),
        ]);
        write(&dir, "A.esp", &bytes);
        let npcs = NpcCatalog::open(&dir, &["A.esp".to_string()]);
        let key = |id| FormKey { plugin: "a.esp".into(), id };
        let s = npcs.stats(&key(0x20), None).unwrap();
        assert_eq!((s.class.as_str(), s.level, s.auto, s.essential, s.protected), ("Bow Woman", Level::Player { times: 1.0, least: 10, most: 80 }, true, false, true));
        let n = s.at(11);
        assert_eq!((n.health, n.magicka, n.skills[2], n.skills[0]), (50 - 5 + 100 + 50, 50, 25 + 2 * 10, 15), "two skill points a level, as the setting says");
        let can: Vec<_> = s.abilities.iter().map(|a| (a.name.as_str(), a.kind, a.racial)).collect();
        assert_eq!(can, [("Fast Healing", "Spell", false), ("RacePower", "Ability", true)]);
        assert_eq!((s.perks[0].name.as_str(), s.perks[0].rank), ("Overdraw", 2));
        let copy = npcs.stats(&key(0x21), None).unwrap();
        assert_eq!((copy.class.as_str(), copy.level, copy.perks.len(), copy.protected), ("Bow Woman", s.level, 0, false), "the level and class are the template's, the perks aren't");
        assert_eq!(copy.notes.len(), 1);
    }
}
