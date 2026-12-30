//! Finding the armours in a load order and the models they are worn as.
//!
//! In Skyrim an armour (`ARMO`) doesn't name its models. It lists
//! "armatures" (`ARMA`), each holding the model for one race and sex, and
//! the armature that counts is the last one in the load order: a mod such as
//! UNP Vanilla Outfits works by overriding vanilla armatures with refitted
//! models. So [`ArmourCatalog`] reads every enabled plugin's `ARMA` records
//! once, keeps the winner for each, and then answers "which armours does this
//! plugin add or change, and what do they look like" with the models the game
//! would load.
//!
//! The models are the female ones (the male one if an armature has no female
//! model) for the human races: armatures made for Argonians and Khajiit are
//! left out, unless an armour has nothing else.
//!
//! Names of vanilla armours are in string tables (`strings\skyrim_english.strings`
//! in `Skyrim - Interface.bsa`) because the base plugins are localized; they are
//! looked up through an [`AssetResolver`] when one is given.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};

mod choices;
mod group;
mod recipe;
pub use choices::{EffectChoice, ItemChoice, ItemKind};
pub use group::{AddonModels, GroupModel, MergedBody, GroupEffect, GroupEnchantment, GroupIngredient, GroupPlugin, GroupRecipe, GroupSpec};
pub use recipe::{Ingredient, Recipe, ARMOUR_TABLE_KEYWORD, FORGE_KEYWORD, FORGE_PLUGIN};

use crate::assets::AssetResolver;
use crate::paint::{TintLayer, TintMask};
use crate::records::{PluginFile, Record, decode_text};

/// Which record a FormID means once the plugin it was written in is taken into account.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FormKey {
    /// The defining plugin's file name, lower case.
    pub plugin: String,
    /// The FormID without its plugin index.
    pub id: u32,
}

/// Skyrim.esm's Argonian and Khajiit races: their armatures aren't what a human wears.
const BEAST_RACES: [u32; 2] = [0x0001_3740, 0x0001_3745];
const SKYRIM_ESM: &str = "skyrim.esm";

/// A swap of textures on one shape of a model: the armature's `MO3S` / `MO2S` lists them, and
/// an armour whose armature has some looks different from the armour that shares its model
/// (the Tartan and Dark variants of a mod's outfit are the same mesh with another set).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AltTexture {
    /// The shape's name in the model; every shape with this name takes the swap.
    pub shape: String,
    /// The replacement texture paths by [`crate::nif::slot`], like `textures/armor/x_alt.dds`;
    /// an empty string leaves that slot as the model has it.
    pub textures: Vec<String>,
}

/// A raw alternate-texture entry before its texture-set record is looked up.
#[derive(Debug, Clone)]
pub(crate) struct AltRef {
    pub(crate) shape: String,
    pub(crate) set: FormKey,
}

#[derive(Debug, Clone)]
struct Arma {
    race: Option<FormKey>,
    female: Option<String>,
    male: Option<String>,
    female_alts: Vec<AltRef>,
    male_alts: Vec<AltRef>,
    /// The biped slots the armature occupies (bit 0 is slot 30); 0 if it says none.
    slots: u32,
}

/// A name as a record holds it: the text, or a string table ID in a localized plugin.
#[derive(Debug, Clone)]
enum RawText {
    Text(String),
    Id(u32),
}

/// A magic effect (`MGEF`) or an enchantment (`ENCH`): both have a name and an editor ID, and
/// an enchantment has effects.
#[derive(Debug, Clone)]
struct Magic {
    /// The plugin the record was read from, whose string table holds a localized name.
    file: String,
    editor_id: String,
    name: Option<RawText>,
    /// For an enchantment: each effect's record, magnitude, area and duration.
    effects: Vec<(FormKey, f32, u32, u32)>,
}

/// String tables by plugin name, read when first needed while resolving names.
type StringTables = HashMap<String, Option<HashMap<u32, String>>>;

/// A mask a race's face can be tinted with: makeup, warpaint, dirt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaceMask {
    /// Its number, by which a character's tint layers ([`crate::paint::TintLayer`]) name it.
    pub index: u16,
    /// As the record has it.
    pub path: String,
    /// What it is for: 1 lips, 2 cheeks, 3 eyeliner, 4 upper eye socket, 5 lower eye socket, 6 the skin tone, 7 paint, 8 laugh lines,
    /// 9 lower cheeks, 10 nose, 11 chin, 12 neck, 13 forehead, 14 dirt. Tattoos and freckles say nothing.
    pub kind: Option<u16>,
    /// The colours the character creation screen offers for it (`CLFM`).
    pub colours: Vec<FormKey>,
}

impl FaceMask {
    /// The mask that is the skin tone itself, over the whole face.
    pub const SKIN_TONE: u16 = 6;
}

/// What a race's face can be painted and textured with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FaceChoices {
    pub masks: Vec<FaceMask>,
    /// The complexions: texture sets for the face, with their editor IDs.
    pub complexions: Vec<(FormKey, String)>,
}

impl FaceChoices {
    pub fn mask(&self, index: u16) -> Option<&FaceMask> {
        self.masks.iter().find(|m| m.index == index)
    }

    /// The layers of paint ready to mix into the face's colours, and the numbers of those this race has no mask for.
    pub fn make_up(&self, layers: &[TintLayer]) -> (Vec<TintMask>, Vec<u16>) {
        let (mut out, mut unknown) = (Vec::new(), Vec::new());
        for t in layers {
            let mask = self.mask(t.index);
            match t.texture.clone().or_else(|| mask.map(|m| m.path.clone())) {
                Some(path) => out.push(TintMask { path, colour: t.colour, strength: t.strength, skin: mask.is_some_and(|m| m.kind == Some(FaceMask::SKIN_TONE)) }),
                None => unknown.push(t.index),
            }
        }
        (out, unknown)
    }
}

/// Which body a model is for: armours have a mesh for women and one for men.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BodySex {
    #[default]
    Female,
    Male,
}

impl From<crate::saves::Sex> for BodySex {
    /// A save's sex; one that is neither (nothing in the game) is drawn as female.
    fn from(sex: crate::saves::Sex) -> Self {
        if sex == crate::saves::Sex::Male { BodySex::Male } else { BodySex::Female }
    }
}

/// The models an armour is worn as on one body.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelSet {
    /// Game paths of the worn models, like `meshes/armor/iron/f/cuirassf_1.nif`.
    pub models: Vec<String>,
    /// For each of `models`, the slots of the armature that wears it (bit 0 is slot 30; 0 if
    /// the armature gives none).
    pub slots: Vec<u32>,
    /// For each of `models`, the texture swaps its armature applies (usually none).
    pub alt_textures: Vec<Vec<AltTexture>>,
}

/// Light, heavy or clothing: the armour type in the second field of `BOD2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArmourKind {
    Light,
    Heavy,
    Clothing,
}

/// One effect of an enchantment, as the game lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct EnchantEffect {
    /// The magic effect's name ("Fortify Sneak"), or its editor ID if it has none.
    pub name: String,
    /// The magic effect's record (`MGEF`), by the plugin that defines it.
    pub effect: FormKey,
    pub magnitude: f32,
    /// The area of effect in feet, 0 for none.
    pub area: u32,
    /// In seconds; 0 for an effect that lasts as long as the item is worn.
    pub duration: u32,
}

/// What an armour is enchanted with.
#[derive(Debug, Clone, PartialEq)]
pub struct Enchantment {
    /// The enchantment's name, or its editor ID if it has none (most vanilla ones have none).
    pub name: String,
    pub effects: Vec<EnchantEffect>,
}

/// What the game says about an armour: what its record holds besides what it looks like.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ArmourStats {
    pub kind: Option<ArmourKind>,
    /// The armour rating as the game shows it (the record stores it times 100).
    pub rating: f32,
    pub weight: f32,
    /// The base value, in gold.
    pub value: u32,
    /// The editor IDs of its keywords (`ArmorMaterialIron`, `ArmorCuirass`, ...).
    pub keywords: Vec<String>,
    pub enchantment: Option<Enchantment>,
}

/// What a weapon is: the animation type in its record (`DNAM`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WeaponKind {
    HandToHand,
    OneHandSword,
    OneHandDagger,
    OneHandAxe,
    OneHandMace,
    TwoHandSword,
    TwoHandAxe,
    Bow,
    Staff,
    Crossbow,
}

impl WeaponKind {
    fn from_code(code: u8) -> Option<Self> {
        use WeaponKind::*;
        Some(match code {
            0 => HandToHand,
            1 => OneHandSword,
            2 => OneHandDagger,
            3 => OneHandAxe,
            4 => OneHandMace,
            5 => TwoHandSword,
            6 => TwoHandAxe,
            7 => Bow,
            8 => Staff,
            9 => Crossbow,
            _ => return None,
        })
    }

    /// As the game says it: "One-handed sword", "Two-handed axe", "Bow".
    pub fn label(self) -> &'static str {
        use WeaponKind::*;
        match self {
            HandToHand => "Hand to hand",
            OneHandSword => "One-handed sword",
            OneHandDagger => "One-handed dagger",
            OneHandAxe => "One-handed axe",
            OneHandMace => "One-handed mace",
            TwoHandSword => "Two-handed sword",
            TwoHandAxe => "Two-handed axe",
            Bow => "Bow",
            Staff => "Staff",
            Crossbow => "Crossbow",
        }
    }

    /// The skeleton node the game sheathes this kind of weapon on (`WeaponDagger` on the ankle,
    /// `WeaponBack` for the big ones), or `None` for fists.
    pub fn sheath_node(self) -> Option<&'static str> {
        use WeaponKind::*;
        Some(match self {
            HandToHand => return None,
            OneHandSword => "WeaponSword",
            OneHandDagger => "WeaponDagger",
            OneHandAxe => "WeaponAxe",
            OneHandMace => "WeaponMace",
            TwoHandSword | TwoHandAxe | Staff => "WeaponBack",
            Bow | Crossbow => "WeaponBow",
        })
    }

    pub fn two_handed(self) -> bool {
        use WeaponKind::*;
        matches!(self, TwoHandSword | TwoHandAxe | Bow | Crossbow)
    }
}

/// What a weapon record says about it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WeaponStats {
    pub kind: Option<WeaponKind>,
    /// Base damage.
    pub damage: u32,
    pub speed: f32,
    pub reach: f32,
    /// The flat damage a critical hit adds.
    pub crit_damage: u32,
    pub weight: f32,
    pub value: u32,
    pub keywords: Vec<String>,
    pub enchantment: Option<Enchantment>,
}

/// A weapon record. The model is how it looks held, with no hand to hold it: not drawn like an
/// armour, which is worn on a body.
#[derive(Debug, Clone, PartialEq)]
pub struct Weapon {
    pub key: FormKey,
    /// The plugin this entry was read from, and the one that first defines the weapon.
    pub plugin: String,
    pub defined_in: String,
    pub editor_id: String,
    pub name: Option<String>,
    /// Its game path, like `meshes/weapons/iron/irondagger.nif`.
    pub model: Option<String>,
    pub stats: WeaponStats,
}

impl Weapon {
    /// The name, or the editor ID if the name couldn't be read.
    pub fn label(&self) -> &str {
        self.name.as_deref().filter(|n| !n.is_empty()).unwrap_or(&self.editor_id)
    }
}

/// An armour record and what it's worn as.
#[derive(Debug, Clone, PartialEq)]
pub struct Armour {
    pub key: FormKey,
    /// The plugin this entry was read from (it may only override the record).
    pub plugin: String,
    /// The plugin that first defines the armour.
    pub defined_in: String,
    pub editor_id: String,
    /// The in-game name, if it could be read.
    pub name: Option<String>,
    /// The biped slots it covers, as a bit set: bit 0 is slot 30.
    pub slots: u32,
    /// What it is worn as by women, and by men. An armature with a model for only one sex
    /// gives that one to both.
    pub female: ModelSet,
    pub male: ModelSet,
    /// Armatures it lists that no loaded plugin defines.
    pub missing_armatures: usize,
    /// Its value, weight, armour rating, type, keywords and enchantment.
    pub stats: ArmourStats,
}

const SLOT_NAMES: [&str; 14] =
    ["Head", "Hair", "Body", "Hands", "Forearms", "Amulet", "Ring", "Feet", "Calves", "Shield", "Tail", "Long hair", "Circlet", "Ears"];

impl Armour {
    /// The name, or the editor ID if the name couldn't be read.
    pub fn label(&self) -> &str {
        self.name.as_deref().filter(|n| !n.is_empty()).unwrap_or(&self.editor_id)
    }

    /// The models worn on `sex`'s body.
    pub fn models_for(&self, sex: BodySex) -> &ModelSet {
        match sex {
            BodySex::Female => &self.female,
            BodySex::Male => &self.male,
        }
    }

    /// Whether this entry changes an armour another plugin added.
    pub fn is_override(&self) -> bool {
        !self.plugin.eq_ignore_ascii_case(&self.defined_in)
    }

    /// Names of the slots covered ("Body", "Hands", ...); slots with no common name show as "slot 44".
    pub fn slot_names(&self) -> Vec<String> {
        (0..32)
            .filter(|b| self.slots & (1 << b) != 0)
            .map(|b| SLOT_NAMES.get(b).map_or_else(|| format!("slot {}", 30 + b), |n| (*n).to_string()))
            .collect()
    }
}

/// The armours of a load order. Build it once per game; ask it per plugin.
pub struct ArmourCatalog {
    /// Plugins in load order.
    plugins: Vec<PluginFile>,
    armas: HashMap<FormKey, Arma>,
    /// The winning (last in load order) record of each armour addon, for [`ArmourCatalog::model_patch`].
    arma_records: HashMap<FormKey, ArmaRecord>,
    /// Keyword editor IDs, and the enchantments and magic effects, by record.
    keywords: HashMap<FormKey, String>,
    magic: HashMap<FormKey, Magic>,
    /// Texture sets (`TXST`), each as the `TX00`..`TX07` paths by NIF texture slot (see [`TXST_TO_NIF_SLOT`]).
    texture_sets: HashMap<FormKey, Vec<String>>,
    texture_set_names: HashMap<FormKey, String>,
    /// Plugins that couldn't be read, and records skipped, with why.
    problems: Vec<String>,
    language: String,
}

impl ArmourCatalog {
    /// Read the `ARMA` records of `plugins`, given in load order.
    pub fn new(plugins: Vec<PluginFile>) -> Self {
        let mut armas = HashMap::new();
        let mut arma_records = HashMap::new();
        let (mut keywords, mut magic) = (HashMap::new(), HashMap::new());
        let (mut texture_sets, mut texture_set_names) = (HashMap::new(), HashMap::new());
        let mut problems = Vec::new();
        for plugin in &plugins {
            if plugin.has_group(b"TXST") {
                match plugin.records(b"TXST") {
                    Ok(list) => {
                        for r in &list.records {
                            let (plugin_name, id) = plugin.resolve(r.form_id);
                            let key = FormKey { plugin: plugin_name, id };
                            texture_set_names.extend(r.editor_id().map(|name| (key.clone(), name)));
                            texture_sets.insert(key, read_texture_set(r));
                        }
                    }
                    Err(e) => problems.push(format!("{}: {e:#}", plugin.name)),
                }
            }
            for label in [b"KYWD", b"ENCH", b"MGEF"] {
                if !plugin.has_group(label) {
                    continue;
                }
                match plugin.records(label) {
                    Ok(list) => {
                        for r in &list.records {
                            let (plugin_name, id) = plugin.resolve(r.form_id);
                            let key = FormKey { plugin: plugin_name, id };
                            if label == b"KYWD" {
                                keywords.insert(key, r.editor_id().unwrap_or_default());
                            } else {
                                magic.insert(key, read_magic(plugin, r));
                            }
                        }
                    }
                    Err(e) => problems.push(format!("{}: {e:#}", plugin.name)),
                }
            }
            if !plugin.has_group(b"ARMA") {
                continue;
            }
            match plugin.records(b"ARMA") {
                Ok(list) => {
                    problems.extend(list.problems.iter().map(|p| format!("{}: {p}", plugin.name)));
                    for r in &list.records {
                        let (plugin_name, id) = plugin.resolve(r.form_id);
                        let key = FormKey { plugin: plugin_name, id };
                        arma_records.insert(key.clone(), ArmaRecord { record: r.clone(), masters: plugin.masters.clone(), plugin: plugin.name.clone() });
                        armas.insert(key, read_arma(plugin, r));
                    }
                }
                Err(e) => problems.push(format!("{}: {e:#}", plugin.name)),
            }
        }
        ArmourCatalog { plugins, armas, arma_records, keywords, magic, texture_sets, texture_set_names, problems, language: "english".into() }
    }

    /// Open the plugins named in `load_order` (lowest first) from `data_dir`. Names with no
    /// file, and files that can't be read, are skipped and reported in [`Self::problems`].
    pub fn open(data_dir: &Path, load_order: &[String]) -> Self {
        let on_disk: HashMap<String, String> = std::fs::read_dir(data_dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .map(|n| (n.to_ascii_lowercase(), n))
            .collect();
        let mut plugins = Vec::new();
        let mut problems = Vec::new();
        for name in load_order {
            let Some(real) = on_disk.get(&name.to_ascii_lowercase()) else { continue };
            match PluginFile::open(data_dir.join(real)) {
                Ok(p) => plugins.push(p),
                Err(e) => problems.push(format!("{real}: {e:#}")),
            }
        }
        let mut catalog = Self::new(plugins);
        problems.append(&mut catalog.problems);
        catalog.problems = problems;
        catalog
    }

    /// The catalog of an install: its enabled plugins, in load order.
    pub fn for_game(paths: &crate::GamePaths) -> Result<Self> {
        let mut enabled: Vec<_> =
            paths.plugin_status()?.into_iter().filter(|p| p.state == crate::plugins::State::Enabled).collect();
        enabled.sort_by_key(|p| p.load_order);
        let names: Vec<String> = enabled.into_iter().map(|p| p.name).collect();
        Ok(Self::open(&paths.data_dir, &names))
    }

    /// The language of the string tables names are read from (`english` unless changed).
    pub fn set_language(&mut self, language: &str) {
        self.language = language.to_ascii_lowercase();
    }

    /// The texture set (`TXST`) with this key, as game paths by NIF texture slot; "" where it has none.
    pub fn texture_set(&self, key: &FormKey) -> Option<&[String]> {
        self.texture_sets.get(key).map(Vec::as_slice)
    }

    /// What a race's face can be painted and textured with, for one sex. From the last plugin in the load order that has the race.
    pub fn face_choices(&self, race: &str, female: bool) -> FaceChoices {
        let found = self.plugins.iter().rev().filter(|p| p.has_group(b"RACE")).find_map(|p| {
            let list = p.records(b"RACE").ok()?;
            list.records.into_iter().find(|r| r.editor_id().is_some_and(|e| e.eq_ignore_ascii_case(race))).map(|r| (p, r))
        });
        let mut out = FaceChoices::default();
        let Some((plugin, record)) = found else { return out };
        let key = |s: &crate::records::Sub| s.u32().filter(|f| *f != 0).map(|f| plugin.resolve(f)).map(|(plugin, id)| FormKey { plugin, id });
        let (mut woman, mut index) = (false, 0);
        for s in record.subrecords() {
            match &s.kind {
                b"MNAM" => woman = false,
                b"FNAM" => woman = true,
                _ if woman != female => {}
                b"FTSM" | b"FTSF" => out.complexions.extend(key(&s).map(|k| (k.clone(), self.texture_set_names.get(&k).cloned().unwrap_or_default()))),
                b"TINI" if s.data.len() >= 2 => index = u16::from_le_bytes([s.data[0], s.data[1]]),
                b"TINT" => out.masks.push(FaceMask { index, path: s.string(), kind: None, colours: Vec::new() }),
                b"TINP" if s.data.len() >= 2 => {
                    if let Some(m) = out.masks.last_mut().filter(|m| m.index == index) {
                        m.kind = Some(u16::from_le_bytes([s.data[0], s.data[1]]));
                    }
                }
                b"TINC" => {
                    if let Some(m) = out.masks.last_mut().filter(|m| m.index == index) {
                        m.colours.extend(key(&s).filter(|k| !m.colours.contains(k)));
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Plugins and records that couldn't be read.
    pub fn problems(&self) -> &[String] {
        &self.problems
    }

    /// Whether the load order has a plugin of this name (any case), for stats that exist only
    /// with it, like Survival Mode's warmth.
    pub fn has_plugin(&self, name: &str) -> bool {
        self.plugins.iter().any(|p| p.name.eq_ignore_ascii_case(name))
    }

    /// The plugins that have armour records (adding or changing), with how many, in load order.
    pub fn plugins_with_armours(&self) -> Vec<(String, usize)> {
        self.plugins_with(b"ARMO")
    }

    /// The plugins that add or change weapons, in load order, with how many.
    pub fn plugins_with_weapons(&self) -> Vec<(String, usize)> {
        self.plugins_with(b"WEAP")
    }

    fn plugins_with(&self, label: &[u8; 4]) -> Vec<(String, usize)> {
        self.plugins.iter().filter(|p| p.has_group(label)).filter_map(|p| p.count(label).ok().filter(|&n| n > 0).map(|n| (p.name.clone(), n))).collect()
    }

    /// The weapons `plugin` adds or changes, by name, as it has them. `resolver` is as for [`Self::armours_in`].
    pub fn weapons_in(&self, plugin: &str, resolver: Option<&AssetResolver>) -> Result<Vec<Weapon>> {
        let file = self.plugins.iter().find(|p| p.name.eq_ignore_ascii_case(plugin)).with_context(|| format!("{plugin} isn't in the load order"))?;
        let strings = if file.is_localized() { resolver.and_then(|r| self.string_table(r, file)) } else { None };
        let mut tables = StringTables::new();
        let read = |r: &Record| {
            let (plugin, id) = file.resolve(r.form_id);
            self.read_weapon(file, r, FormKey { plugin, id }, strings.as_ref(), resolver, &mut tables)
        };
        let mut out: Vec<Weapon> = file.records(b"WEAP")?.records.iter().map(read).collect();
        out.sort_by_cached_key(|w| w.label().to_lowercase());
        Ok(out)
    }

    /// The armours `plugin` adds or changes. `resolver` finds the string tables for names;
    /// without one only plugins that store names inline have them.
    pub fn armours_in(&self, plugin: &str, resolver: Option<&AssetResolver>) -> Result<Vec<Armour>> {
        let file = self
            .plugins
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(plugin))
            .with_context(|| format!("{plugin} isn't in the load order"))?;
        let list = file.records(b"ARMO")?;
        let strings = if file.is_localized() { resolver.and_then(|r| self.string_table(r, file)) } else { None };
        let mut tables = StringTables::new();
        let mut out: Vec<Armour> = list.records.iter().map(|r| self.read_armour(file, r, strings.as_ref(), resolver, &mut tables)).collect();
        out.sort_by_cached_key(|a| a.label().to_lowercase());
        Ok(out)
    }

    /// Armours of every plugin whose name or editor ID contains `text` (any case), most
    /// specific plugin last in load order: the entry that wins comes first for each armour.
    pub fn search(&self, text: &str, resolver: Option<&AssetResolver>) -> Vec<Armour> {
        let needle = text.to_lowercase();
        let mut found: Vec<Armour> = Vec::new();
        for (name, _) in self.plugins_with_armours().into_iter().rev() {
            for a in self.armours_in(&name, resolver).unwrap_or_default() {
                if (a.label().to_lowercase().contains(&needle) || a.editor_id.to_lowercase().contains(&needle))
                    && !found.iter().any(|f| f.key == a.key)
                {
                    found.push(a);
                }
            }
        }
        found
    }

    /// The armour each of `keys` names, as the load order has it (the last plugin to change a
    /// record wins), in the order of `keys`; a key no plugin has an armour record for is left out.
    pub fn armours_for(&self, keys: &[FormKey], resolver: Option<&AssetResolver>) -> Vec<Armour> {
        let mut found: Vec<Option<Armour>> = vec![None; keys.len()];
        for (name, _) in self.plugins_with_armours().into_iter().rev() {
            if found.iter().all(Option::is_some) {
                break;
            }
            for a in self.armours_in(&name, resolver).unwrap_or_default() {
                for (slot, key) in found.iter_mut().zip(keys) {
                    if slot.is_none() && a.key == *key {
                        *slot = Some(a.clone());
                    }
                }
            }
        }
        found.into_iter().flatten().collect()
    }

    fn defined_in(&self, key: &FormKey) -> String {
        self.plugins.iter().find(|p| p.name.eq_ignore_ascii_case(&key.plugin)).map_or_else(|| key.plugin.clone(), |p| p.name.clone())
    }

    fn string_table(&self, resolver: &AssetResolver, file: &PluginFile) -> Option<HashMap<u32, String>> {
        let stem = file.name.rsplit_once('.').map_or(file.name.as_str(), |(s, _)| s);
        let bytes = resolver.read_asset(&format!("strings/{stem}_{}.strings", self.language)).ok().flatten()?;
        parse_strings(&bytes)
    }

    /// A name from a record of `file`, from its string table if it is an ID.
    fn text(&self, raw: &RawText, file: &str, resolver: Option<&AssetResolver>, tables: &mut StringTables) -> Option<String> {
        let text = match raw {
            RawText::Text(t) => t.clone(),
            RawText::Id(id) => tables
                .entry(file.to_ascii_lowercase())
                .or_insert_with(|| {
                    let f = self.plugins.iter().find(|p| p.name.eq_ignore_ascii_case(file))?;
                    self.string_table(resolver?, f)
                })
                .as_ref()?
                .get(id)
                .cloned()?,
        };
        // A string ID left where text should be isn't a name.
        (!text.is_empty() && !text.chars().any(char::is_control)).then_some(text)
    }

    fn enchantment(&self, key: &FormKey, resolver: Option<&AssetResolver>, tables: &mut StringTables) -> Option<Enchantment> {
        let ench = self.magic.get(key)?;
        let name = ench.name.as_ref().and_then(|n| self.text(n, &ench.file, resolver, tables)).unwrap_or_else(|| ench.editor_id.clone());
        let effects = ench
            .effects
            .iter()
            .map(|(effect, magnitude, area, duration)| {
                let name = self.magic.get(effect).map(|m| {
                    m.name.as_ref().and_then(|n| self.text(n, &m.file, resolver, tables)).unwrap_or_else(|| m.editor_id.clone())
                });
                EnchantEffect { name: name.unwrap_or_else(|| format!("{:06X}", effect.id)), effect: effect.clone(), magnitude: *magnitude, area: *area, duration: *duration }
            })
            .collect();
        Some(Enchantment { name, effects })
    }

    /// The weapon each of `keys` names, as the load order has it (the last plugin to change a
    /// record wins), in the order of `keys`; a key no plugin has a weapon record for is left out.
    pub fn weapons_for(&self, keys: &[FormKey], resolver: Option<&AssetResolver>) -> Vec<Weapon> {
        let mut found: Vec<Option<Weapon>> = vec![None; keys.len()];
        let mut tables = StringTables::new();
        for file in self.plugins.iter().rev().filter(|p| p.has_group(b"WEAP")) {
            if found.iter().all(Option::is_some) {
                break;
            }
            let Ok(list) = file.records(b"WEAP") else { continue };
            let strings = if file.is_localized() { resolver.and_then(|r| self.string_table(r, file)) } else { None };
            for r in &list.records {
                let (plugin, id) = file.resolve(r.form_id);
                let key = FormKey { plugin, id };
                let Some(at) = keys.iter().position(|k| *k == key).filter(|&at| found[at].is_none()) else { continue };
                found[at] = Some(self.read_weapon(file, r, key, strings.as_ref(), resolver, &mut tables));
            }
        }
        found.into_iter().flatten().collect()
    }

    fn read_weapon(
        &self,
        file: &PluginFile,
        r: &Record,
        key: FormKey,
        strings: Option<&HashMap<u32, String>>,
        resolver: Option<&AssetResolver>,
        tables: &mut StringTables,
    ) -> Weapon {
        let mut name = None;
        let mut model = None;
        let mut stats = WeaponStats::default();
        let mut enchantment = None;
        let form_key = |f: u32| {
            let (plugin, id) = file.resolve(f);
            FormKey { plugin, id }
        };
        for s in r.subrecords() {
            let u32_at = |o: usize| s.data.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
            let f32_at = |o: usize| s.data.get(o..o + 4).map(|b| f32::from_le_bytes(b.try_into().unwrap()));
            let u16_at = |o: usize| s.data.get(o..o + 2).map(|b| u16::from_le_bytes(b.try_into().unwrap()));
            match &s.kind {
                b"FULL" if file.is_localized() => name = s.u32().and_then(|i| strings?.get(&i).cloned()),
                b"FULL" => name = Some(s.string()),
                b"MODL" => model = Some(game_path(&s.string())),
                b"DATA" => {
                    stats.value = u32_at(0).unwrap_or(0);
                    stats.weight = f32_at(4).unwrap_or(0.0);
                    stats.damage = u16_at(8).map_or(0, u32::from);
                }
                b"DNAM" => {
                    stats.kind = s.data.first().and_then(|&c| WeaponKind::from_code(c));
                    stats.speed = f32_at(4).unwrap_or(0.0);
                    stats.reach = f32_at(8).unwrap_or(0.0);
                }
                b"CRDT" => stats.crit_damage = u16_at(0).map_or(0, u32::from),
                b"KWDA" => {
                    for i in 0..s.data.len() / 4 {
                        if let Some(word) = u32_at(i * 4) {
                            let key = form_key(word);
                            stats.keywords.push(self.keywords.get(&key).cloned().unwrap_or_else(|| format!("{:06X}", key.id)));
                        }
                    }
                }
                b"EITM" => enchantment = s.u32().map(form_key),
                _ => {}
            }
        }
        // A string ID left where text should be isn't a name.
        let name = name.filter(|n| !n.chars().any(char::is_control));
        stats.enchantment = enchantment.and_then(|key| self.enchantment(&key, resolver, tables));
        Weapon {
            defined_in: self.defined_in(&key),
            plugin: file.name.clone(),
            key,
            editor_id: r.editor_id().unwrap_or_default(),
            name,
            model,
            stats,
        }
    }

    fn read_armour(
        &self,
        file: &PluginFile,
        r: &Record,
        strings: Option<&HashMap<u32, String>>,
        resolver: Option<&AssetResolver>,
        tables: &mut StringTables,
    ) -> Armour {
        let (plugin, id) = file.resolve(r.form_id);
        let key = FormKey { plugin, id };
        let (mut name, mut slots) = (None, 0);
        let mut addons = Vec::new();
        let mut stats = ArmourStats::default();
        let mut enchantment = None;
        let form_key = |f: u32| {
            let (plugin, id) = file.resolve(f);
            FormKey { plugin, id }
        };
        for s in r.subrecords() {
            let (u32_at, f32_at) = (
                |o: usize| s.data.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap())),
                |o: usize| s.data.get(o..o + 4).map(|b| f32::from_le_bytes(b.try_into().unwrap())),
            );
            match &s.kind {
                b"FULL" if file.is_localized() => name = s.u32().and_then(|i| strings?.get(&i).cloned()),
                b"FULL" => name = Some(s.string()),
                b"BOD2" => {
                    slots = s.u32().unwrap_or(0);
                    stats.kind = match u32_at(4) {
                        Some(0) => Some(ArmourKind::Light),
                        Some(1) => Some(ArmourKind::Heavy),
                        Some(2) => Some(ArmourKind::Clothing),
                        _ => None,
                    };
                }
                b"BODT" => slots = s.u32().unwrap_or(0),
                b"DATA" => {
                    stats.value = u32_at(0).unwrap_or(0);
                    stats.weight = f32_at(4).unwrap_or(0.0);
                }
                b"DNAM" => stats.rating = u32_at(0).map_or(0.0, |v| v as i32 as f32 / 100.0),
                b"KWDA" => {
                    for i in 0..s.data.len() / 4 {
                        if let Some(word) = u32_at(i * 4) {
                            let key = form_key(word);
                            stats.keywords.push(self.keywords.get(&key).cloned().unwrap_or_else(|| format!("{:06X}", key.id)));
                        }
                    }
                }
                b"EITM" => enchantment = s.u32().map(form_key),
                b"MODL" => addons.extend(s.u32().map(|f| {
                    let (plugin, id) = file.resolve(f);
                    FormKey { plugin, id }
                })),
                _ => {}
            }
        }
        // A string ID left where text should be isn't a name.
        let name = name.filter(|n| !n.chars().any(char::is_control));
        let found: Vec<&Arma> = addons.iter().filter_map(|k| self.armas.get(k)).collect();
        let missing_armatures = addons.len() - found.len();
        let human: Vec<&Arma> = found.iter().copied().filter(|a| !a.race.as_ref().is_some_and(is_beast_race)).collect();
        let chosen = if human.is_empty() { found } else { human };
        let set = |sex: BodySex| {
            let mut out = ModelSet::default();
            for a in &chosen {
                // The armature's model for this body, else the other one's.
                let (own, other, own_alts, other_alts) = match sex {
                    BodySex::Female => (&a.female, &a.male, &a.female_alts, &a.male_alts),
                    BodySex::Male => (&a.male, &a.female, &a.male_alts, &a.female_alts),
                };
                let (model, alts) = if own.is_some() { (own.as_ref(), own_alts) } else { (other.as_ref(), other_alts) };
                if let Some(m) = model {
                    let path = game_path(m);
                    if !out.models.contains(&path) {
                        out.models.push(path);
                        out.slots.push(a.slots);
                        out.alt_textures.push(
                            alts.iter()
                                .filter_map(|r| self.texture_sets.get(&r.set).map(|t| AltTexture { shape: r.shape.clone(), textures: t.clone() }))
                                .collect(),
                        );
                    }
                }
            }
            out
        };
        let (female, male) = (set(BodySex::Female), set(BodySex::Male));
        stats.enchantment = enchantment.and_then(|key| self.enchantment(&key, resolver, tables));
        Armour {
            defined_in: self.defined_in(&key),
            plugin: file.name.clone(),
            key,
            editor_id: r.editor_id().unwrap_or_default(),
            name,
            slots,
            female,
            male,
            missing_armatures,
            stats,
        }
    }
}

fn is_beast_race(k: &FormKey) -> bool {
    k.plugin == SKYRIM_ESM && BEAST_RACES.contains(&k.id)
}

/// An enchantment's or a magic effect's name and, for an enchantment, its effects.
fn read_magic(plugin: &PluginFile, r: &Record) -> Magic {
    let mut magic = Magic { file: plugin.name.clone(), editor_id: r.editor_id().unwrap_or_default(), name: None, effects: Vec::new() };
    for s in r.subrecords() {
        match &s.kind {
            b"FULL" if plugin.is_localized() => magic.name = s.u32().map(RawText::Id),
            b"FULL" => magic.name = Some(RawText::Text(s.string())),
            b"EFID" => {
                if let Some(f) = s.u32() {
                    let (plugin_name, id) = plugin.resolve(f);
                    magic.effects.push((FormKey { plugin: plugin_name, id }, 0.0, 0, 0));
                }
            }
            b"EFIT" => {
                let at = |o: usize| s.data.get(o..o + 4).map(|b| <[u8; 4]>::try_from(b).unwrap());
                if let (Some(last), Some(m), Some(a), Some(d)) = (magic.effects.last_mut(), at(0), at(4), at(8)) {
                    last.1 = f32::from_le_bytes(m);
                    last.2 = u32::from_le_bytes(a);
                    last.3 = u32::from_le_bytes(d);
                }
            }
            _ => {}
        }
    }
    magic
}

fn read_arma(plugin: &PluginFile, r: &Record) -> Arma {
    let (mut race, mut female, mut male, mut slots) = (None, None, None, 0);
    let (mut female_alts, mut male_alts) = (Vec::new(), Vec::new());
    for s in r.subrecords() {
        match &s.kind {
            b"BOD2" | b"BODT" => slots = s.u32().unwrap_or(0),
            b"MO3S" => female_alts = read_alt_refs(plugin, s.data),
            b"MO2S" => male_alts = read_alt_refs(plugin, s.data),
            b"RNAM" => {
                race = s.u32().map(|f| {
                    let (plugin, id) = plugin.resolve(f);
                    FormKey { plugin, id }
                })
            }
            b"MOD3" => female = Some(s.string()),
            b"MOD2" => male = Some(s.string()),
            _ => {}
        }
    }
    Arma { race, female, male, female_alts, male_alts, slots }
}

/// An armour addon's winning record and where it came from, for writing a patch that overrides it.
struct ArmaRecord {
    record: Record,
    /// The masters of the plugin it came from, and that plugin's own name: what its FormIDs' top bytes index.
    masters: Vec<String>,
    plugin: String,
}

/// A plugin that points armour addons at other models, and what it did.
#[derive(Debug, Clone, Default)]
pub struct ModelPatch {
    /// The plugin file, empty when no addon uses any of the models.
    pub bytes: Vec<u8>,
    /// How many armour addons it overrides.
    pub addons: usize,
    /// The models (game paths) no armour addon uses, so nothing was pointed anywhere for them.
    pub unused: Vec<String>,
}

/// The subrecords of an `ARMA` that hold no FormID and that a patch copies as they are.
const ARMA_PLAIN: [&[u8; 4]; 13] =
    [b"EDID", b"BOD2", b"BODT", b"DNAM", b"MOD2", b"MOD3", b"MOD4", b"MOD5", b"MO2T", b"MO3T", b"MO4T", b"MO5T", b"OBND"];
/// The ones that are one FormID (`MODL` is one per additional race), and the ones that list texture swaps with FormIDs in them.
const ARMA_FORMS: [&[u8; 4]; 8] = [b"RNAM", b"MODL", b"SNDD", b"ONAM", b"NAM0", b"NAM1", b"NAM2", b"NAM3"];
const ARMA_ALTS: [&[u8; 4]; 4] = [b"MO2S", b"MO3S", b"MO4S", b"MO5S"];
/// The model subrecords of an addon: male, female, and the first-person pair.
const ARMA_MODELS: [&[u8; 4]; 4] = [b"MOD2", b"MOD3", b"MOD4", b"MOD5"];

/// A model path as an addon stores it, as a game path in lower case without the `meshes/` folder, to compare.
fn model_key(path: &str) -> String {
    let p = path.replace('\\', "/").to_ascii_lowercase();
    p.strip_prefix("meshes/").unwrap_or(&p).to_string()
}

impl ArmourCatalog {
    /// A light plugin that overrides every armour addon using one of the models in `swaps` (`(game path, game path to use instead)`),
    /// each of its model subrecords that names the first replaced by the second, and nothing else about the addon changed. Each
    /// override copies the addon's last version in the load order, so whatever other plugins changed is kept, and the plugin has to load
    /// after all of them. An addon with a subrecord this does not know is an error rather than a guess, and nothing is returned.
    pub fn model_patch(&self, swaps: &[(String, String)], description: &str) -> Result<ModelPatch> {
        let wanted: Vec<(String, String)> = swaps.iter().map(|(from, to)| (model_key(from), model_key(to).replace('/', "\\"))).collect();
        let swap = |model: &str| wanted.iter().find(|(from, _)| *from == model_key(model)).map(|(_, to)| to.clone());
        let mut picked: Vec<(&FormKey, &ArmaRecord)> = self
            .arma_records
            .iter()
            .filter(|(_, a)| a.record.subrecords().any(|s| ARMA_MODELS.iter().any(|k| s.is(k)) && swap(&s.string()).is_some()))
            .collect();
        let position = |plugin: &str| self.plugins.iter().position(|p| p.name.eq_ignore_ascii_case(plugin)).unwrap_or(usize::MAX);
        picked.sort_by_key(|(k, _)| (position(&k.plugin), k.id));
        let mut unused: Vec<String> = Vec::new();
        for (from, _) in swaps {
            let key = model_key(from);
            if !picked.iter().any(|(_, a)| a.record.subrecords().any(|s| ARMA_MODELS.iter().any(|k| s.is(k)) && model_key(&s.string()) == key)) {
                unused.push(from.clone());
            }
        }
        let mut needed: std::collections::BTreeSet<(usize, String)> = std::collections::BTreeSet::new();
        for (_, a) in &picked {
            for m in a.masters.iter().chain(std::iter::once(&a.plugin)) {
                needed.insert((position(m), m.clone()));
            }
        }
        let masters: Vec<String> = needed.into_iter().map(|(_, m)| m).collect();
        anyhow::ensure!(masters.len() < 0xFE, "the patch would need {} masters", masters.len());
        let index_of = |name: &str| masters.iter().position(|m| m.eq_ignore_ascii_case(name));
        let mut records = Vec::new();
        for (key, a) in &picked {
            records.push(patched_addon(a, &index_of, &swap, None).with_context(|| format!("the armour addon {}:{:06X}", key.plugin, key.id))?);
        }
        let bytes = crate::hair::build_plugin(&masters, b"ARMA", description, &records);
        Ok(ModelPatch { bytes, addons: records.len(), unused })
    }
}

/// What to make of an addon when it is copied as a new record of a plugin instead of overriding the original: its editor ID, its FormID
/// (the plugin's own index and the ID in it) and the slots it takes.
struct AddonCopy<'a> {
    editor_id: &'a str,
    form_id: u32,
    slots: u32,
    /// Subrecords whose data is replaced as a whole: the model paths (`MOD2`, `MOD3`) as text, and the texture-swap lists (`MO2S`, `MO3S`)
    /// already encoded with FormIDs numbered by the new plugin's masters.
    replace: &'a [([u8; 4], Vec<u8>)],
}

/// An addon record with its model paths swapped, uncompressed and its FormIDs numbered by the patch's masters. With `copy`, the record is
/// a new one (its own editor ID, FormID and slots) rather than the original's override.
fn patched_addon(src: &ArmaRecord, index_of: &dyn Fn(&str) -> Option<usize>, swap: &dyn Fn(&str) -> Option<String>, copy: Option<&AddonCopy>) -> Result<Vec<u8>> {
    let remap = |form: u32| -> Result<u32> {
        let i = (form >> 24) as usize;
        let owner = src.masters.get(i).unwrap_or(&src.plugin);
        let n = index_of(owner).with_context(|| format!("{owner} isn't among the patch's masters"))?;
        Ok(((n as u32) << 24) | (form & 0x00FF_FFFF))
    };
    let mut body = Vec::with_capacity(src.record.data().len());
    for s in src.record.subrecords() {
        let mut data = s.data.to_vec();
        if let (Some(copy), true) = (copy, s.is(b"EDID")) {
            data = copy.editor_id.as_bytes().to_vec();
            data.push(0);
        } else if let (Some(copy), true) = (copy, s.is(b"BOD2") || s.is(b"BODT")) {
            // The slots are the first four bytes of either body template; the rest (the armour type) stays.
            data.get_mut(..4).context("a body template with no slots")?.copy_from_slice(&copy.slots.to_le_bytes());
        } else if let Some((_, with)) = copy.and_then(|c| c.replace.iter().find(|(k, _)| s.is(k))) {
            data = with.clone();
        } else if ARMA_MODELS.iter().any(|k| s.is(k)) {
            if let Some(to) = swap(&s.string()) {
                data = to.into_bytes();
                data.push(0);
            }
        } else if ARMA_FORMS.iter().any(|k| s.is(k)) {
            let chunk = data.get_mut(..4).context("a FormID subrecord shorter than a FormID")?;
            let form = u32::from_le_bytes((&*chunk).try_into().unwrap());
            chunk.copy_from_slice(&remap(form)?.to_le_bytes());
        } else if ARMA_ALTS.iter().any(|k| s.is(k)) {
            // A count, then for each: a length-prefixed shape name, the texture set's FormID and the 3D index.
            let u32_at = |d: &[u8], o: usize| d.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
            let count = u32_at(&data, 0).context("a texture swap list with no count")?;
            let mut q = 4;
            for _ in 0..count {
                let len = u32_at(&data, q).context("a texture swap cut short")? as usize;
                let at = q + 4 + len;
                let form = u32_at(&data, at).context("a texture swap cut short")?;
                data[at..at + 4].copy_from_slice(&remap(form)?.to_le_bytes());
                q = at + 8;
            }
        } else if !ARMA_PLAIN.iter().any(|k| s.is(k)) {
            anyhow::bail!("it has a {} subrecord this does not know how to copy", String::from_utf8_lossy(&s.kind));
        }
        anyhow::ensure!(data.len() <= u16::MAX as usize, "a subrecord is too large to copy");
        body.extend_from_slice(&s.kind);
        body.extend_from_slice(&(data.len() as u16).to_le_bytes());
        body.extend_from_slice(&data);
    }
    // What is to be replaced that the addon did not have is added (a model for a body it had none for).
    if let Some(copy) = copy {
        for (kind, with) in copy.replace {
            if !src.record.subrecords().any(|s| s.is(kind)) {
                body.extend_from_slice(kind);
                body.extend_from_slice(&(with.len() as u16).to_le_bytes());
                body.extend_from_slice(with);
            }
        }
    }
    let mut out = b"ARMA".to_vec();
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&(src.record.flags & !crate::hair::COMPRESSED).to_le_bytes());
    let form_id = match copy {
        Some(copy) => copy.form_id,
        None => remap(src.record.form_id)?,
    };
    out.extend_from_slice(&form_id.to_le_bytes());
    out.extend_from_slice(&[0u8; 4]); // version control
    out.extend_from_slice(&crate::hair::FORM_VERSION.to_le_bytes());
    out.extend_from_slice(&[0u8; 2]);
    out.extend_from_slice(&body);
    Ok(out)
}

/// An alternate-textures subrecord: a count, then for each a length-prefixed shape name, the
/// texture set's FormID and the shape's 3D index (not used: shapes are matched by name).
pub(crate) fn read_alt_refs(plugin: &PluginFile, data: &[u8]) -> Vec<AltRef> {
    let u32_at = |o: usize| data.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let mut out = Vec::new();
    let Some(count) = u32_at(0) else { return out };
    let mut q = 4;
    for _ in 0..count {
        let Some(len) = u32_at(q) else { break };
        let (start, end) = (q + 4, q + 4 + len as usize);
        let (Some(name), Some(form)) = (data.get(start..end), u32_at(end)) else { break };
        let (plugin_name, id) = plugin.resolve(form);
        out.push(AltRef { shape: decode_text(name), set: FormKey { plugin: plugin_name, id } });
        q = end + 8; // the form and the 3D index
    }
    out
}

/// Which NIF texture slot each of a `TXST` record's `TX00` to `TX07` fills: diffuse, normal,
/// environment mask, glow, height, environment, multilayer, and backlight/specular.
pub const TXST_TO_NIF_SLOT: [usize; 8] = [0, 1, 5, 2, 3, 4, 6, 7];

/// A texture set's paths by NIF slot, as game paths (`textures/...`); "" where it has none.
pub(crate) fn read_texture_set(r: &Record) -> Vec<String> {
    let mut out = vec![String::new(); 8];
    for s in r.subrecords() {
        if let [b'T', b'X', b'0', d @ b'0'..=b'7'] = s.kind {
            let path = s.string().replace('\\', "/").to_ascii_lowercase();
            if !path.is_empty() {
                out[TXST_TO_NIF_SLOT[(d - b'0') as usize]] = if path.starts_with("textures/") { path } else { format!("textures/{path}") };
            }
        }
    }
    out
}

/// Put an armour's texture swaps on a parsed model: each shape named in `alts` takes the
/// replacement paths for the slots they give.
pub fn apply_alternate_textures(nif: &mut crate::nif::Nif, alts: &[AltTexture]) {
    for alt in alts {
        for m in nif.meshes.iter_mut().filter(|m| m.name.eq_ignore_ascii_case(&alt.shape)) {
            if m.textures.len() < 8 {
                m.textures.resize(8, String::new());
            }
            for (slot, path) in alt.textures.iter().enumerate().filter(|(_, p)| !p.is_empty()) {
                m.textures[slot] = path.clone();
            }
        }
    }
}

/// `Armor\Iron\F\CuirassLight_1.nif` as stored in a record becomes `meshes/armor/iron/f/cuirasslight_1.nif`.
pub(crate) fn game_path(model: &str) -> String {
    let p = model.replace('\\', "/").to_ascii_lowercase();
    if p.starts_with("meshes/") { p } else { format!("meshes/{p}") }
}

/// The biped slot (30 to 61) a skin partition's body-part number means, if it is one: 30 to
/// 61 as they are, and 130 to 161 as the game numbers the head parts (131 is hair, 142 circlet).
pub fn slot_of_part(part: u16) -> Option<u32> {
    match part {
        30..=61 => Some(part as u32),
        130..=161 => Some(part as u32 - 100),
        _ => None,
    }
}

/// Reasons the game won't draw parts of `model` for an armature that occupies the slots in
/// `mask` (bit 0 is slot 30): the game only draws a skin partition whose slot is among the
/// armature's, so a model whose partitions are all on other slots is invisible. A shape counts
/// as drawn if any one of its partitions fits (boots have two), and nothing is said when the
/// armature gives no slots or the shape has no partitions to judge by.
pub fn partition_problems(model: &str, mask: u32, nif: &crate::nif::Nif) -> Vec<String> {
    if mask == 0 {
        return Vec::new();
    }
    let worn: Vec<String> = (0..32).filter(|b| mask & (1 << b) != 0).map(|b| (30 + b).to_string()).collect();
    nif.meshes
        .iter()
        .filter_map(|m| {
            let slots: Vec<u32> = m.body_parts.iter().filter_map(|&p| slot_of_part(p)).collect();
            let fits = slots.iter().any(|s| mask & (1 << (s - 30)) != 0);
            (!slots.is_empty() && !fits).then(|| {
                let on: Vec<String> = slots.iter().map(u32::to_string).collect();
                format!(
                    "{model}: '{}' is on slot {}, but the armature is worn on slot {}, so the game won't draw it",
                    m.name,
                    on.join(" and "),
                    worn.join(", ")
                )
            })
        })
        .collect()
}

impl Armour {
    /// Read each of this armour's models and say what the game won't draw (see [`partition_problems`]).
    pub fn visibility_problems(&self, sex: BodySex, resolver: &AssetResolver) -> Vec<String> {
        let mut out = Vec::new();
        let set = self.models_for(sex);
        for (model, &mask) in set.models.iter().zip(&set.slots) {
            if let Ok(Some(bytes)) = resolver.read_asset(model)
                && let Ok(nif) = crate::nif::parse(&bytes)
            {
                out.extend(partition_problems(model, mask, &nif));
            }
        }
        out
    }
}

/// A `.strings` table: a count and data size, then (id, offset) pairs, then NUL-terminated text.
pub(crate) fn parse_strings(b: &[u8]) -> Option<HashMap<u32, String>> {
    let u32_at = |o: usize| b.get(o..o + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap()));
    let count = u32_at(0)? as usize;
    let data_start = count.checked_mul(8)?.checked_add(8)?;
    (data_start <= b.len()).then_some(())?;
    let mut out = HashMap::with_capacity(count);
    for i in 0..count {
        let id = u32_at(8 + i * 8)?;
        let offset = u32_at(12 + i * 8)? as usize;
        let text = b.get(data_start.checked_add(offset)?..)?;
        let end = text.iter().position(|&c| c == 0)?;
        out.insert(id, decode_text(&text[..end]));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bsa::tests::temp_dir;
    use crate::records::tests::{group, plugin, record, sub, write, zstr};
    use crate::records::{FLAG_LOCALIZED, FLAG_MASTER};

    fn id(n: u32) -> Vec<u8> {
        n.to_le_bytes().to_vec()
    }

    #[test]
    fn a_races_face_choices_are_by_sex_from_the_last_plugin_that_has_it() {
        let dir = temp_dir("tint_masks");
        let race = |man: &str, woman: &str| {
            let mask = |n: u16, path: &str| [sub(b"TINI", &n.to_le_bytes()), sub(b"TINT", &zstr(path))].concat();
            let tone = [mask(16, woman), sub(b"TINP", &6u16.to_le_bytes()), sub(b"TIND", &id(0x10)), sub(b"TINC", &id(0x10)), sub(b"TINC", &id(0x11)), sub(b"TINC", &id(0x10))].concat();
            let subs = [sub(b"EDID", &zstr("NordRace")), sub(b"MNAM", &[]), sub(b"FNAM", &[]), sub(b"NAM0", &[]), sub(b"MNAM", &[]), mask(2, man), sub(b"NAM0", &[]), sub(b"FNAM", &[]), sub(b"FTSF", &id(0x20)), tone, mask(52, "w2.dds")];
            plugin(FLAG_MASTER, &[], &[group(b"TXST", &[record(b"TXST", 0x20, &[sub(b"EDID", &zstr("Freckles"))], false)]), group(b"RACE", &[record(b"RACE", 0x13746, &subs, false)])])
        };
        let first = write(&dir, "Skyrim.esm", &race("m.dds", "w.dds"));
        let second = write(&dir, "Mod.esp", &race("m.dds", "mod.dds"));
        let catalog = ArmourCatalog::new(vec![PluginFile::open(first).unwrap(), PluginFile::open(second).unwrap()]);
        let women = catalog.face_choices("nordrace", true);
        let of = |plugin: &str, id| FormKey { plugin: plugin.into(), id };
        let mask = |index, path: &str, kind, colours| FaceMask { index, path: path.into(), kind, colours };
        assert_eq!(women.masks, [mask(16, "mod.dds", Some(6), vec![of("mod.esp", 0x10), of("mod.esp", 0x11)]), mask(52, "w2.dds", None, vec![])]);
        assert_eq!(women.complexions, [(of("mod.esp", 0x20), "Freckles".to_string())]);
        assert_eq!(catalog.face_choices("NordRace", false), FaceChoices { masks: vec![mask(2, "m.dds", None, vec![])], complexions: vec![] });
        assert_eq!(catalog.face_choices("ElfRace", true), FaceChoices::default());

        let layer = |index, texture: Option<&str>| TintLayer { index, colour: [1, 2, 3], strength: 0.5, texture: texture.map(String::from) };
        let (ready, unknown) = women.make_up(&[layer(16, None), layer(7, None), layer(52, Some("own.dds"))]);
        assert_eq!(ready.iter().map(|m| (m.path.as_str(), m.skin)).collect::<Vec<_>>(), [("mod.dds", true), ("own.dds", false)]);
        assert_eq!(unknown, [7]);
    }

    fn arma_rec(form: u32, edid: &str, race: u32, female: Option<&str>, male: Option<&str>) -> Vec<u8> {
        let mut subs = vec![sub(b"EDID", &zstr(edid)), sub(b"RNAM", &id(race))];
        if let Some(m) = male {
            subs.push(sub(b"MOD2", &zstr(m)));
        }
        if let Some(f) = female {
            subs.push(sub(b"MOD3", &zstr(f)));
        }
        record(b"ARMA", form, &subs, false)
    }

    fn armo_rec(form: u32, edid: &str, full: Option<&[u8]>, slots: u32, addons: &[u32]) -> Vec<u8> {
        let mut subs = vec![sub(b"EDID", &zstr(edid))];
        if let Some(f) = full {
            subs.push(sub(b"FULL", f));
        }
        subs.push(sub(b"BOD2", &[id(slots), id(1)].concat()));
        for a in addons {
            subs.push(sub(b"MODL", &id(*a)));
        }
        record(b"ARMO", form, &subs, false)
    }

    /// A tiny "Skyrim.esm" (localized) and a mod that overrides one armature and adds an armour.
    fn install(tag: &str) -> (std::path::PathBuf, ArmourCatalog) {
        let data = temp_dir(tag).join("Data");
        std::fs::create_dir_all(data.join("strings")).unwrap();
        let skyrim = plugin(
            FLAG_MASTER | FLAG_LOCALIZED,
            &[],
            &[
                group(
                    b"ARMA",
                    &[
                        arma_rec(0x100, "IronAA", 0x19, Some("Armor\\Iron\\F\\Cuirass_1.nif"), Some("Armor\\Iron\\M\\Cuirass_1.nif")),
                        arma_rec(0x101, "IronAA_Argonian", 0x13740, Some("Armor\\Iron\\Arg\\Cuirass_1.nif"), None),
                        arma_rec(0x102, "MaleOnlyAA", 0x19, None, Some("Armor\\Misc\\Male_1.nif")),
                    ],
                ),
                group(
                    b"ARMO",
                    &[
                        armo_rec(0x200, "ArmorIron", Some(&id(7)), 0b100, &[0x100, 0x101]),
                        armo_rec(0x201, "ArmorOdd", Some(&id(8)), 0b1000, &[0x102, 0x999]),
                        armo_rec(0x202, "ArmorBeastOnly", Some(&id(9)), 0b1, &[0x101]),
                    ],
                ),
            ],
        );
        std::fs::write(data.join("Skyrim.esm"), skyrim).unwrap();
        // Strings table: ids 7, 8, 9.
        let texts = ["Iron Armor", "Odd Armor", "Beast Armor"];
        let mut table = (texts.len() as u32).to_le_bytes().to_vec();
        let blob: Vec<u8> = texts.iter().flat_map(|t| zstr(t)).collect();
        table.extend_from_slice(&(blob.len() as u32).to_le_bytes());
        let mut off = 0u32;
        for (i, t) in texts.iter().enumerate() {
            table.extend_from_slice(&(7 + i as u32).to_le_bytes());
            table.extend_from_slice(&off.to_le_bytes());
            off += t.len() as u32 + 1;
        }
        table.extend_from_slice(&blob);
        std::fs::write(data.join("strings/Skyrim_English.STRINGS"), table).unwrap();

        // A mod, loading after: refits the iron armature (override), and adds its own armour,
        // whose FormIDs are in plugin 1 (after the master).
        let modp = plugin(
            0,
            &["Skyrim.esm"],
            &[
                group(b"ARMA", &[arma_rec(0x0000_0100, "IronAA", 0x19, Some("Armor\\Iron\\F\\UNP_Cuirass_1.nif"), Some("Armor\\Iron\\M\\Cuirass_1.nif")), arma_rec(0x0100_0800, "NewAA", 0x0000_0019, Some("Mod\\New_1.nif"), None)]),
                group(
                    b"ARMO",
                    &[
                        armo_rec(0x0100_0801, "ModArmour", Some(&zstr("Mod Armour")), 0b100, &[0x0100_0800]),
                        // An override of the vanilla iron armour, with the same addons.
                        // (A plugin that isn't localized stores the name inline, as the editor writes it.)
                        armo_rec(0x0000_0200, "ArmorIron", Some(&zstr("Iron Armor")), 0b100, &[0x0000_0100, 0x0000_0101]),
                        // A damaged one with a raw string ID where text should be: no name, not garbage.
                        armo_rec(0x0000_0201, "ArmorOdd", Some(&id(8)), 0b1000, &[0x0000_0102]),
                    ],
                ),
            ],
        );
        write(&data, "Mod.esp", &modp);
        let order = ["Skyrim.esm", "Mod.esp"].map(String::from);
        let catalog = ArmourCatalog::open(&data, &order);
        (data, catalog)
    }

    /// Not a test: DATA=<Data dir> PLUGINS=<Plugins.txt>. Swaps every model any armour addon of the load order uses and checks the
    /// patch can be made (no addon has a subrecord it does not know how to copy) and that it reads back.
    #[test]
    #[ignore]
    fn a_patch_can_be_made_for_every_armour_addon_of_a_real_load_order() {
        let data = std::path::PathBuf::from(std::env::var("DATA").expect("DATA=<Data dir>"));
        let plugins = std::path::PathBuf::from(std::env::var("PLUGINS").expect("PLUGINS=<Plugins.txt>"));
        let mut order: Vec<String> = crate::plugins::parse_plugins_txt(&plugins).unwrap().into_iter().filter(|e| e.active).map(|e| e.name).collect();
        order.retain(|n| !n.eq_ignore_ascii_case("Arcanaeum Edits.esp"));
        let catalog = ArmourCatalog::open(&data, &order);
        let mut swaps: Vec<(String, String)> = Vec::new();
        for a in catalog.arma_records.values() {
            for s in a.record.subrecords() {
                if ARMA_MODELS.iter().any(|k| s.is(k)) {
                    let m = s.string();
                    swaps.push((format!("meshes/{}", model_key(&m)), format!("meshes/arcanaeum/{}", model_key(&m))));
                }
            }
        }
        swaps.sort();
        swaps.dedup();
        let patch = catalog.model_patch(&swaps, "stress").unwrap();
        println!("{} addons, {} models swapped, patch of {} bytes, {} masters needed; unused {}", catalog.arma_records.len(), swaps.len(), patch.bytes.len(), {
            let tmp = std::env::temp_dir().join("arcanaeum_stress.esp");
            std::fs::write(&tmp, &patch.bytes).unwrap();
            PluginFile::open(&tmp).unwrap().masters.len()
        }, patch.unused.len());
        assert_eq!(patch.addons, catalog.arma_records.len().min(patch.addons));
        assert!(patch.addons > 100);
    }

    #[test]
    fn a_model_patch_points_the_addons_that_use_a_model_at_another_one_and_loads_after_what_it_copies() {
        let (data, catalog) = install("model_patch");
        // Skyrim.esm's iron cuirass addon is overridden by Mod.esp with UNP_Cuirass_1; Mod.esp also adds NewAA with New_1.
        let swaps = [
            ("meshes/armor/iron/f/unp_cuirass_1.nif".to_string(), "meshes/arcanaeum/armor/iron/f/unp_cuirass_1.nif".to_string()),
            ("meshes/Mod/New_1.nif".to_string(), "meshes/arcanaeum/mod/new_1.nif".to_string()),
            ("meshes/never/used_1.nif".to_string(), "meshes/arcanaeum/never/used_1.nif".to_string()),
        ];
        let patch = catalog.model_patch(&swaps, "Test patch.").unwrap();
        assert_eq!(patch.addons, 2);
        assert_eq!(patch.unused, ["meshes/never/used_1.nif"], "a model no addon uses is said");
        write(&data, "Arcanaeum Edits.esp", &patch.bytes);
        // Read back: its masters are the plugins the copies came from, in load order, and the models are swapped.
        let file = PluginFile::open(data.join("Arcanaeum Edits.esp")).unwrap();
        assert_eq!(file.masters, ["Skyrim.esm", "Mod.esp"]);
        assert!(file.is_light());
        let list = file.records(b"ARMA").unwrap();
        assert_eq!(list.records.len(), 2);
        let by_edid: std::collections::HashMap<String, &Record> = list.records.iter().map(|r| (r.editor_id().unwrap(), r)).collect();
        let female = |r: &Record| r.subrecords().find(|s| s.is(b"MOD3")).map(|s| s.string());
        assert_eq!(female(by_edid["IronAA"]).as_deref(), Some("arcanaeum\\armor\\iron\\f\\unp_cuirass_1.nif"));
        assert_eq!(female(by_edid["NewAA"]).as_deref(), Some("arcanaeum\\mod\\new_1.nif"));
        // The male model of IronAA was not named in the swaps and is as Mod.esp had it; the race is renumbered by the patch's masters.
        assert_eq!(by_edid["IronAA"].subrecords().find(|s| s.is(b"MOD2")).map(|s| s.string()).as_deref(), Some("Armor\\Iron\\M\\Cuirass_1.nif"));
        assert_eq!(by_edid["IronAA"].subrecords().find(|s| s.is(b"RNAM")).and_then(|s| s.u32()), Some(0x19));
        // Overrides keep the FormIDs of what they override: IronAA is Skyrim.esm's 0x100 (index 0), NewAA is Mod.esp's 0x800 (index 1).
        assert_eq!(by_edid["IronAA"].form_id, 0x0000_0100);
        assert_eq!(by_edid["NewAA"].form_id, 0x0100_0800);
        // Read as an armour catalog, with the patch last, the addons now point at the new models.
        let after = ArmourCatalog::open(&data, &["Skyrim.esm", "Mod.esp", "Arcanaeum Edits.esp"].map(String::from));
        let mod_armour = after.armours_in("Mod.esp", None).unwrap();
        let new_models: Vec<&str> = mod_armour.iter().flat_map(|a| a.female.models.iter().map(String::as_str)).collect();
        assert!(new_models.contains(&"meshes/arcanaeum/mod/new_1.nif"), "{new_models:?}");
        // No model used: no plugin at all.
        let none = catalog.model_patch(&[("meshes/nothing_1.nif".to_string(), "meshes/x_1.nif".to_string())], "x").unwrap();
        assert!(none.bytes.is_empty() && none.addons == 0);
    }

    #[test]
    fn a_group_is_one_new_armour_that_lists_the_addons_of_its_pieces() {
        let (data, catalog) = install("group_plugin");
        let key = |id: u32| FormKey { plugin: "Skyrim.esm".into(), id };
        let spec = |object_id: u32, edid: &str, pieces: &[u32]| GroupSpec {
            object_id,
            editor_id: edid.into(),
            name: format!("{edid} name"),
            pieces: pieces.iter().map(|p| key(*p)).collect(),
            value: None,
            weight: None,
            armour_rating: None,
            enchantment: None,
            recipe: None,
            tempering: None,
            slots: None,
            model: None,
        };
        // ArmorIron (slot bit 2, addons 100 101) and ArmorOdd (slot bit 3). Mod.esp, loading after, overrides ArmorOdd with the one addon 102
        // (Skyrim.esm's had 102 and 999): a group copies what the game would use, so it takes that, and Mod.esp is a master.
        let mut second = spec(0x801, "Second", &[0x201]);
        second.value = Some(500);
        second.weight = Some(2.5);
        second.armour_rating = Some(30.0);
        let plugin = catalog.group_plugin(&[spec(0x800, "IronAndOdd", &[0x200, 0x201]), second], "Test groups.").unwrap();
        assert_eq!(plugin.masters, ["Skyrim.esm", "Mod.esp"]);
        write(&data, "Arcanaeum Groups.esp", &plugin.bytes);
        let file = PluginFile::open(data.join("Arcanaeum Groups.esp")).unwrap();
        assert!(file.is_light());
        assert_eq!(file.masters, ["Skyrim.esm", "Mod.esp"]);
        let list = file.records(b"ARMO").unwrap();
        assert_eq!(list.records.len(), 2);
        let one = &list.records[0];
        // The new record is the plugin's own: its index is past the masters.
        assert_eq!(one.form_id, 0x0200_0800);
        assert_eq!(one.editor_id().as_deref(), Some("IronAndOdd"));
        let addons: Vec<u32> = one.subrecords().filter(|s| s.is(b"MODL")).filter_map(|s| s.u32()).collect();
        assert_eq!(addons, [0x100, 0x101, 0x102], "the addons of both pieces as the game would use them, in order");
        let slots = one.subrecords().find(|s| s.is(b"BOD2")).and_then(|s| s.u32());
        assert_eq!(slots, Some(0b1100), "the union of the slots");
        // Without stats of their own the pieces' (here none) add up; with them, the group's own are written.
        let two = &list.records[1];
        let data_of = |r: &Record| r.subrecords().find(|s| s.is(b"DATA")).map(|s| s.data.to_vec()).unwrap();
        assert_eq!(data_of(two), [500u32.to_le_bytes(), 2.5f32.to_le_bytes()].concat());
        assert_eq!(two.subrecords().find(|s| s.is(b"DNAM")).and_then(|s| s.u32()), Some(3000));
        // Read as an armour catalog with the plugin last, the group is an armour with its own name and both pieces' slots.
        let after = ArmourCatalog::open(&data, &["Skyrim.esm", "Mod.esp", "Arcanaeum Groups.esp"].map(String::from));
        let armours = after.armours_in("Arcanaeum Groups.esp", None).unwrap();
        let group = armours.iter().find(|a| a.editor_id == "IronAndOdd").unwrap();
        assert_eq!(group.name.as_deref(), Some("IronAndOdd name"));
        assert_eq!(group.slots, 0b1100);
        assert!(group.female.models.iter().any(|m| m.contains("cuirass_1.nif")), "{:?}", group.female.models);
        // Mistakes are errors, and nothing is returned.
        assert!(catalog.group_plugin(&[spec(0x7FF, "Low", &[0x200])], "x").is_err(), "an ID below a light plugin's range");
        assert!(catalog.group_plugin(&[spec(0x1000, "High", &[0x200])], "x").is_err(), "an ID above it");
        assert!(catalog.group_plugin(&[spec(0x800, "A", &[0x200]), spec(0x800, "B", &[0x201])], "x").is_err(), "an ID used twice");
        assert!(catalog.group_plugin(&[spec(0x800, "None", &[0x5555])], "x").is_err(), "a piece that isn't there");
        assert!(catalog.group_plugin(&[spec(0x800, "Empty", &[])], "x").is_err(), "no pieces");
        assert!(catalog.group_plugin(&[], "x").unwrap().bytes.is_empty(), "no groups, no plugin");
    }

    /// With a real load order: the Druid cape and quiver belt as one group, written to `$OUT`; and how many of the load order's armours
    /// the writer can use as the base of a group (the ones it refuses have a subrecord it does not know how to copy).
    #[test]
    #[ignore]
    fn groups_can_be_made_from_the_armours_of_a_real_load_order() {
        let data = std::path::PathBuf::from(std::env::var("DATA").expect("DATA=<Data dir>"));
        let plugins = std::path::PathBuf::from(std::env::var("PLUGINS").expect("PLUGINS=<Plugins.txt>"));
        let mut order: Vec<String> = crate::plugins::parse_plugins_txt(&plugins).unwrap().into_iter().filter(|e| e.active).map(|e| e.name).collect();
        order.retain(|n| !n.eq_ignore_ascii_case("Arcanaeum Groups.esp"));
        // Plugins.txt does not list the base game's plugins; the game loads them first.
        for (i, base) in ["Skyrim.esm", "Update.esm", "Dawnguard.esm", "HearthFires.esm", "Dragonborn.esm"].iter().enumerate() {
            if !order.iter().any(|n| n.eq_ignore_ascii_case(base)) {
                order.insert(i, base.to_string());
            }
        }
        let catalog = ArmourCatalog::open(&data, &order);
        let druid = catalog.armours_in("DX Druid Armor.esp", None).unwrap();
        let key = |edid: &str| druid.iter().find(|a| a.editor_id == edid).unwrap().key.clone();
        // The enchantment of the two together: every effect of both.
        let effects: Vec<GroupEffect> = ["DX_Druid_QuiverBelt", "DX_Druid_Cape"]
            .iter()
            .flat_map(|edid| druid.iter().find(|a| a.editor_id == *edid).unwrap().stats.enchantment.clone().unwrap().effects)
            .map(|e| GroupEffect { effect: e.effect, magnitude: e.magnitude, area: e.area, duration: e.duration })
            .collect();
        // The recipes of the two added up, item by item.
        let all = catalog.forge_recipes(None);
        let mut sum: Vec<GroupIngredient> = Vec::new();
        for edid in ["DX_Druid_QuiverBelt", "DX_Druid_Cape"] {
            let piece = druid.iter().find(|a| a.editor_id == edid).unwrap();
            for i in &all[&piece.key].ingredients {
                match sum.iter_mut().find(|s| s.item == i.item) {
                    Some(s) => s.count += i.count,
                    None => sum.push(GroupIngredient { item: i.item.clone(), count: i.count }),
                }
            }
        }
        let recipe = Some(GroupRecipe { object_id: 0x802, editor_id: "ArcGroupCapeAndBeltRecipe".into(), ingredients: sum });
        let spec = GroupSpec {
            object_id: 0x800,
            editor_id: "ArcGroupCapeAndBelt".into(),
            name: "Druid Cape and Belt".into(),
            pieces: vec![key("DX_Druid_QuiverBelt"), key("DX_Druid_Cape")],
            value: None,
            weight: None,
            armour_rating: None,
            enchantment: Some(GroupEnchantment { object_id: 0x801, editor_id: "ArcGroupCapeAndBeltEnch".into(), name: String::new(), effects }),
            recipe,
            tempering: None,
            // Slot 47 (the back, where backpacks go) left, 48 taken instead: the belt's addon is copied with it.
            slots: Some((1 << 16) | (1 << 18)),
            model: None,
        };
        let started = std::time::Instant::now();
        let effects: Vec<EffectChoice> = catalog.magic_effects(None).into_iter().filter(|e| e.worn).collect();
        let items = catalog.ingredient_choices(None);
        println!("{} armour effects and {} ingredient items in {:?}", effects.len(), items.len(), started.elapsed());
        let find = |name: &str| effects.iter().find(|e| e.editor_id.to_lowercase().contains(name)).map(|e| (e.name.clone(), e.editor_id.clone()));
        println!("fortify archery: {:?}; fortify health: {:?}", find("fortifyarchery"), find("abfortifyhealth"));
        println!("some items: {:?}", items.iter().filter(|c| c.name.to_lowercase().contains("ingot")).take(5).map(|c| format!("{} ({:?})", c.name, c.kind)).collect::<Vec<_>>());
        let started = std::time::Instant::now();
        let recipes = catalog.forge_recipes(None);
        println!("{} forge recipes in {:?}", recipes.len(), started.elapsed());
        for edid in ["DX_Druid_Cape", "DX_Druid_QuiverBelt"] {
            let a = druid.iter().find(|a| a.editor_id == edid).unwrap();
            println!("{edid}: {:?}", recipes.get(&a.key).map(|r| r.ingredients.iter().map(|i| format!("{} x{}", i.name, i.count)).collect::<Vec<_>>()));
        }
        let plugin = catalog.group_plugin(&[spec], "real").unwrap();
        println!("cape and belt: {} bytes, masters {:?}", plugin.bytes.len(), plugin.masters);
        if let Some(out) = std::env::var_os("OUT") {
            std::fs::write(out, &plugin.bytes).unwrap();
        }
        // Every armour as a one-piece group, in batches that fit a light plugin's IDs.
        let (mut ok, mut refused) = (0usize, std::collections::BTreeMap::<String, usize>::new());
        let mut all = Vec::new();
        for (name, _) in catalog.plugins_with_armours() {
            all.extend(catalog.armours_in(&name, None).unwrap());
        }
        for a in &all {
            let spec = GroupSpec { object_id: 0x800, editor_id: "X".into(), name: "X".into(), pieces: vec![a.key.clone()], value: None, weight: None, armour_rating: None, enchantment: None, recipe: None, tempering: None, slots: None, model: None };
            match catalog.group_plugin(&[spec], "x") {
                Ok(_) => ok += 1,
                Err(e) => {
                    let why = format!("{e:#}");
                    let why = why.split(": ").last().unwrap_or(&why).to_string();
                    *refused.entry(why).or_default() += 1;
                }
            }
        }
        println!("{} armours: {ok} usable as a base; refused: {refused:#?}", all.len());
    }

    #[test]
    fn a_group_can_have_an_enchantment_of_its_own_made_of_the_effects_it_is_given() {
        let (data, catalog) = install("group_enchant");
        let fx = |id: u32, magnitude: f32, duration: u32| GroupEffect { effect: FormKey { plugin: "Skyrim.esm".into(), id }, magnitude, area: 0, duration };
        let spec = |ench: Option<GroupEnchantment>| GroupSpec {
            object_id: 0x800,
            editor_id: "Enchanted".into(),
            name: "Enchanted set".into(),
            pieces: vec![FormKey { plugin: "Skyrim.esm".into(), id: 0x200 }],
            value: None,
            weight: None,
            armour_rating: None,
            enchantment: ench,
            recipe: None,
            tempering: None,
            slots: None,
            model: None,
        };
        let ench = GroupEnchantment { object_id: 0x801, editor_id: "EnchantedEnch".into(), name: "Set Enchant".into(), effects: vec![fx(0x500, 25.0, 0), fx(0x501, 10.0, 0)] };
        let plugin = catalog.group_plugin(&[spec(Some(ench.clone()))], "x").unwrap();
        write(&data, "Arcanaeum Groups.esp", &plugin.bytes);
        let file = PluginFile::open(data.join("Arcanaeum Groups.esp")).unwrap();
        // The enchantment is a record of the plugin's own, a constant effect on the wearer, with the effects in order.
        let own = file.masters.len() as u32;
        let enchs = file.records(b"ENCH").unwrap().records;
        assert_eq!(enchs.len(), 1);
        assert_eq!(enchs[0].form_id, (own << 24) | 0x801);
        assert_eq!(enchs[0].editor_id().as_deref(), Some("EnchantedEnch"));
        let sub = |r: &Record, k: &[u8; 4]| r.subrecords().find(|s| s.is(k)).map(|s| s.data.to_vec()).unwrap();
        assert_eq!(sub(&enchs[0], b"FULL"), b"Set Enchant\0");
        let enit = sub(&enchs[0], b"ENIT");
        assert_eq!((enit.len(), u32_le(&enit, 8), u32_le(&enit, 16), u32_le(&enit, 20)), (36, 0, 0, 6), "constant effect, on the wearer, an enchantment");
        let ids: Vec<u32> = enchs[0].subrecords().filter(|s| s.is(b"EFID")).filter_map(|s| s.u32()).collect();
        assert_eq!(ids, [0x500, 0x501]);
        let efit: Vec<f32> = enchs[0].subrecords().filter(|s| s.is(b"EFIT")).map(|s| f32::from_le_bytes(s.data[..4].try_into().unwrap())).collect();
        assert_eq!(efit, [25.0, 10.0]);
        // The armour points at it, and the plugin's next free ID is past both records.
        let armo = &file.records(b"ARMO").unwrap().records[0];
        assert_eq!(armo.subrecords().find(|s| s.is(b"EITM")).and_then(|s| s.u32()), Some((own << 24) | 0x801));
        // Read as an armour catalog, the group is enchanted with those effects.
        let after = ArmourCatalog::open(&data, &["Skyrim.esm", "Mod.esp", "Arcanaeum Groups.esp"].map(String::from));
        let group = after.armours_in("Arcanaeum Groups.esp", None).unwrap().into_iter().find(|a| a.editor_id == "Enchanted").unwrap();
        let e = group.stats.enchantment.expect("the group has an enchantment");
        assert_eq!((e.name.as_str(), e.effects.len(), e.effects[0].magnitude, e.effects[1].magnitude), ("Set Enchant", 2, 25.0, 10.0));
        // No enchantment, or one with no effects: none is written, and the armour has none (not its piece's).
        for none in [None, Some(GroupEnchantment { effects: vec![], ..ench.clone() })] {
            let plain = catalog.group_plugin(&[spec(none)], "x").unwrap();
            write(&data, "Arcanaeum Groups.esp", &plain.bytes);
            let f = PluginFile::open(data.join("Arcanaeum Groups.esp")).unwrap();
            assert!(!f.has_group(b"ENCH"));
            assert!(f.records(b"ARMO").unwrap().records[0].subrecords().all(|s| !s.is(b"EITM")));
        }
        // Mistakes: an ID that is the group's own, or outside the range, or an effect from a plugin that isn't there.
        let bad = |e: GroupEnchantment| catalog.group_plugin(&[spec(Some(e))], "x").is_err();
        assert!(bad(GroupEnchantment { object_id: 0x800, ..ench.clone() }), "the group's own ID");
        assert!(bad(GroupEnchantment { object_id: 0x1000, ..ench.clone() }), "out of the range");
        assert!(bad(GroupEnchantment { effects: vec![GroupEffect { effect: FormKey { plugin: "Gone.esp".into(), id: 1 }, magnitude: 1.0, area: 0, duration: 0 }], ..ench.clone() }));
        assert!(bad(GroupEnchantment { effects: vec![fx(0x500, f32::NAN, 0)], ..ench }), "a magnitude that is not a number");
    }

    fn u32_le(d: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(d[at..at + 4].try_into().unwrap())
    }

    /// A tiny Skyrim.esm with an armour, two ingredients and its forge and tempering recipes, and a mod that changes the forge recipe.
    fn recipe_install(tag: &str) -> (std::path::PathBuf, ArmourCatalog) {
        let data = temp_dir(tag).join("Data");
        std::fs::create_dir_all(&data).unwrap();
        let cobj = |form: u32, edid: &str, made: u32, bench: u32, parts: &[(u32, u32)]| {
            let mut subs = vec![sub(b"EDID", &zstr(edid)), sub(b"COCT", &id(parts.len() as u32))];
            subs.extend(parts.iter().map(|(item, n)| sub(b"CNTO", &[id(*item), id(*n)].concat())));
            subs.push(sub(b"CNAM", &id(made)));
            subs.push(sub(b"BNAM", &id(bench)));
            subs.push(sub(b"NAM1", &1u16.to_le_bytes()));
            record(b"COBJ", form, &subs, false)
        };
        let misc = |form: u32, name: &str| record(b"MISC", form, &[sub(b"EDID", &zstr(name)), sub(b"FULL", &zstr(name))], false);
        let skyrim = plugin(
            FLAG_MASTER,
            &[],
            &[
                group(b"MISC", &[misc(0x300, "Iron Ingot"), misc(0x301, "Leather Strips")]),
                group(b"ARMO", &[armo_rec(0x200, "ArmorIron", Some(&zstr("Iron Armor")), 0b100, &[]), armo_rec(0x201, "ArmorRobe", Some(&zstr("Robe")), 0b1000, &[])]),
                group(b"COBJ", &[cobj(0x400, "RecipeIron", 0x200, FORGE_KEYWORD, &[(0x300, 3), (0x301, 5)]), cobj(0x401, "TemperIron", 0x200, ARMOUR_TABLE_KEYWORD, &[(0x300, 1)])]),
            ],
        );
        write(&data, "Skyrim.esm", &skyrim);
        // The mod makes the iron armour with 4 ingots and 2 of its own ingot, and adds a misc item.
        let modp = plugin(
            0,
            &["Skyrim.esm"],
            &[group(b"MISC", &[misc(0x0100_0800, "Mod Ingot")]), group(b"COBJ", &[cobj(0x0000_0400, "RecipeIron", 0x200, FORGE_KEYWORD, &[(0x300, 4), (0x0100_0800, 2)])])],
        );
        write(&data, "Mod.esp", &modp);
        let catalog = ArmourCatalog::open(&data, &["Skyrim.esm", "Mod.esp"].map(String::from));
        (data, catalog)
    }

    #[test]
    fn the_forge_recipe_of_an_armour_is_what_the_last_plugin_says_and_tempering_is_not_one() {
        let (_data, catalog) = recipe_install("forge_recipes");
        let recipes = catalog.forge_recipes(None);
        let iron = recipes.get(&FormKey { plugin: "skyrim.esm".into(), id: 0x200 }).expect("the iron armour has a recipe");
        let parts: Vec<(&str, u32, u32)> = iron.ingredients.iter().map(|i| (i.name.as_str(), i.item.id, i.count)).collect();
        assert_eq!(parts, [("Iron Ingot", 0x300, 4), ("Mod Ingot", 0x800, 2)], "the mod's version of the recipe, with names read from the records");
        assert_eq!(iron.created, 1);
        assert_eq!(iron.ingredients[1].item.plugin, "mod.esp");
        assert!(!recipes.contains_key(&FormKey { plugin: "skyrim.esm".into(), id: 0x201 }), "no recipe, none");
        // Without the mod: the game's own, and the tempering recipe at the grindstone is not read as the way to make it.
        // Improving at the armour workbench is its own recipe for the same armour.
        let tempering = catalog.tempering_recipes(None);
        let t = &tempering[&FormKey { plugin: "skyrim.esm".into(), id: 0x200 }];
        assert_eq!(t.ingredients.iter().map(|i| (i.name.as_str(), i.count)).collect::<Vec<_>>(), [("Iron Ingot", 1)]);
        let plain = ArmourCatalog::open(&_data, &["Skyrim.esm".to_string()]);
        let iron = &plain.forge_recipes(None)[&FormKey { plugin: "skyrim.esm".into(), id: 0x200 }];
        assert_eq!(iron.ingredients.iter().map(|i| (i.name.as_str(), i.count)).collect::<Vec<_>>(), [("Iron Ingot", 3), ("Leather Strips", 5)]);
    }

    #[test]
    fn a_group_can_be_made_at_the_forge_from_the_ingredients_it_is_given() {
        let (data, catalog) = recipe_install("group_recipe");
        let key = |plugin: &str, id: u32| FormKey { plugin: plugin.into(), id };
        let spec = |recipe: Option<GroupRecipe>| GroupSpec {
            object_id: 0x800,
            editor_id: "Forged".into(),
            name: "Forged set".into(),
            pieces: vec![key("Skyrim.esm", 0x200)],
            value: None,
            weight: None,
            armour_rating: None,
            enchantment: None,
            recipe,
            tempering: None,
            slots: None,
            model: None,
        };
        let recipe = GroupRecipe {
            object_id: 0x801,
            editor_id: "ForgedRecipe".into(),
            ingredients: vec![GroupIngredient { item: key("Skyrim.esm", 0x300), count: 7 }, GroupIngredient { item: key("mod.esp", 0x800), count: 2 }],
        };
        let plugin = catalog.group_plugin(&[spec(Some(recipe.clone()))], "x").unwrap();
        write(&data, "Arcanaeum Groups.esp", &plugin.bytes);
        let file = PluginFile::open(data.join("Arcanaeum Groups.esp")).unwrap();
        assert_eq!(file.masters, ["Skyrim.esm", "Mod.esp"], "the plugins of the ingredients and of the forge");
        // Improving it at the armour workbench is a second record, with the conditions of every armour's.
        let temper = GroupRecipe { object_id: 0x802, editor_id: "ForgedTemper".into(), ingredients: vec![GroupIngredient { item: key("Skyrim.esm", 0x300), count: 1 }] };
        let mut both = spec(Some(recipe.clone()));
        both.tempering = Some(temper.clone());
        write(&data, "Arcanaeum Groups.esp", &catalog.group_plugin(&[both.clone()], "x").unwrap().bytes);
        let two = PluginFile::open(data.join("Arcanaeum Groups.esp")).unwrap().records(b"COBJ").unwrap().records;
        assert_eq!(two.len(), 2);
        let t = two.iter().find(|r| r.editor_id().as_deref() == Some("ForgedTemper")).expect("the tempering record");
        let own = file.masters.len() as u32;
        assert_eq!(t.subrecords().find(|s| s.is(b"BNAM")).and_then(|s| s.u32()), Some(ARMOUR_TABLE_KEYWORD), "at the armour workbench");
        assert_eq!(t.subrecords().find(|s| s.is(b"CNAM")).and_then(|s| s.u32()), Some((own << 24) | 0x800), "it is for the group's armour");
        let conditions: Vec<Vec<u8>> = t.subrecords().filter(|s| s.is(b"CTDA")).map(|s| s.data.to_vec()).collect();
        // The bytes of the two conditions on the game's own tempering recipes (the perk is Skyrim.esm's, index 0 here).
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        assert_eq!(conditions.iter().map(|c| hex(c)).collect::<Vec<_>>(), ["210000000000803f9302000000000000000000000000000000000000ffffffff", "000000000000803fc00100008e210500000000000000000000000000ffffffff"]);
        let forge = two.iter().find(|r| r.editor_id().as_deref() == Some("ForgedRecipe")).unwrap();
        assert!(forge.subrecords().all(|s| !s.is(b"CTDA")), "the forge recipe has none");
        // Two records take two IDs, and the group's own makes three; the next free one is past them.
        assert!(catalog.group_plugin(&[GroupSpec { tempering: Some(GroupRecipe { object_id: 0x801, ..temper }), ..both }], "x").is_err(), "the forge recipe's ID");
        let own = file.masters.len() as u32;
        let cobj = &file.records(b"COBJ").unwrap().records[0];
        assert_eq!((cobj.form_id, cobj.editor_id().as_deref()), ((own << 24) | 0x801, Some("ForgedRecipe")));
        assert_eq!(cobj.subrecords().find(|s| s.is(b"COCT")).and_then(|s| s.u32()), Some(2));
        let parts: Vec<(u32, u32)> = cobj.subrecords().filter(|s| s.is(b"CNTO")).map(|s| (s.u32().unwrap(), u32_le(s.data, 4))).collect();
        assert_eq!(parts, [(0x300, 7), (0x0100_0800, 2)], "items numbered by the plugin's masters");
        assert_eq!(cobj.subrecords().find(|s| s.is(b"CNAM")).and_then(|s| s.u32()), Some((own << 24) | 0x800), "it makes the group's armour");
        assert_eq!(cobj.subrecords().find(|s| s.is(b"BNAM")).and_then(|s| s.u32()), Some(FORGE_KEYWORD), "at the forge (Skyrim.esm is index 0)");
        // The recipe has no conditions, and the plugin's next free ID is past all three records.
        assert!(cobj.subrecords().all(|s| !s.is(b"CTDA")));
        // No recipe, or one with no ingredients: no record.
        for none in [None, Some(GroupRecipe { ingredients: vec![], ..recipe.clone() })] {
            let plain = catalog.group_plugin(&[spec(none)], "x").unwrap();
            write(&data, "Arcanaeum Groups.esp", &plain.bytes);
            assert!(!PluginFile::open(data.join("Arcanaeum Groups.esp")).unwrap().has_group(b"COBJ"));
        }
        // Mistakes.
        let bad = |r: GroupRecipe| catalog.group_plugin(&[spec(Some(r))], "x").is_err();
        assert!(bad(GroupRecipe { object_id: 0x800, ..recipe.clone() }), "the group's own ID");
        assert!(bad(GroupRecipe { ingredients: vec![GroupIngredient { item: key("Skyrim.esm", 0x300), count: 0 }], ..recipe.clone() }), "a count of nothing");
        assert!(bad(GroupRecipe { ingredients: vec![GroupIngredient { item: key("Gone.esp", 0x300), count: 1 }], ..recipe }), "an item of a plugin that isn't there");
    }

    #[test]
    fn the_effects_that_work_on_worn_armour_and_the_items_that_can_be_ingredients_can_be_listed_by_name() {
        let data = temp_dir("choices").join("Data");
        std::fs::create_dir_all(&data).unwrap();
        // 152 bytes of MGEF data: the casting type is at 80 and the delivery at 84.
        let mgef = |form: u32, edid: &str, name: Option<&str>, cast: u32, delivery: u32| {
            let mut d = vec![0u8; 152];
            d[80..84].copy_from_slice(&cast.to_le_bytes());
            d[84..88].copy_from_slice(&delivery.to_le_bytes());
            let mut subs = vec![sub(b"EDID", &zstr(edid))];
            subs.extend(name.map(|n| sub(b"FULL", &zstr(n))));
            subs.push(sub(b"DATA", &d));
            record(b"MGEF", form, &subs, false)
        };
        // 36 bytes of ENIT: the casting type is at 8 and the delivery at 16; then a pair of EFID and EFIT for each effect.
        let ench = |form: u32, edid: &str, name: Option<&str>, cast: u32, delivery: u32, effects: &[(u32, f32)]| {
            let mut enit = vec![0u8; 36];
            enit[8..12].copy_from_slice(&cast.to_le_bytes());
            enit[16..20].copy_from_slice(&delivery.to_le_bytes());
            let mut subs = vec![sub(b"EDID", &zstr(edid))];
            subs.extend(name.map(|n| sub(b"FULL", &zstr(n))));
            subs.push(sub(b"ENIT", &enit));
            for (effect, magnitude) in effects {
                subs.push(sub(b"EFID", &effect.to_le_bytes()));
                subs.push(sub(b"EFIT", &[magnitude.to_le_bytes(), [0; 4], [0; 4]].concat()));
            }
            record(b"ENCH", form, &subs, false)
        };
        let item = |kind: &[u8; 4], form: u32, name: Option<&str>| {
            let mut subs = vec![sub(b"EDID", &zstr(&format!("Item{form:X}")))];
            subs.extend(name.map(|n| sub(b"FULL", &zstr(n))));
            record(kind, form, &subs, false)
        };
        let skyrim = plugin(
            FLAG_MASTER,
            &[],
            &[
                group(b"MGEF", &[
                    mgef(0x500, "FortifyArchery", Some("Fortify Archery"), 0, 0),
                    mgef(0x501, "Firebolt", Some("Fire Damage"), 1, 2),
                    mgef(0x502, "Hidden", None, 0, 0),
                    mgef(0x503, "AbWaterbreathing", Some("Waterbreathing"), 0, 0),
                ]),
                group(b"MISC", &[item(b"MISC", 0x300, Some("Iron Ingot")), item(b"MISC", 0x301, None), item(b"MISC", 0x302, Some("leather"))]),
                group(b"INGR", &[item(b"INGR", 0x310, Some("Blue Mountain Flower"))]),
                group(b"ENCH", &[ench(0x400, "EnchConstant", Some("Archery and Breath"), 0, 0, &[(0x500, 25.0), (0x503, 10.0)]), ench(0x401, "EnchFired", Some("Fired"), 1, 2, &[(0x501, 5.0)]), ench(0x402, "EnchNoName", None, 0, 0, &[(0x503, 1.0)])]),
            ],
        );
        write(&data, "Skyrim.esm", &skyrim);
        // A mod makes the archery effect a spell that is fired, so it no longer works while worn, and adds an item.
        let modp = plugin(0, &["Skyrim.esm"], &[group(b"MGEF", &[mgef(0x500, "FortifyArchery", Some("Fortify Archery"), 1, 0)]), group(b"MISC", &[item(b"MISC", 0x0100_0800, Some("Ebony Strips"))])]);
        write(&data, "Mod.esp", &modp);
        let catalog = ArmourCatalog::open(&data, &["Skyrim.esm", "Mod.esp"].map(String::from));
        let all: Vec<(String, bool)> = catalog.magic_effects(None).into_iter().map(|e| (e.name, e.worn)).collect();
        assert_eq!(
            all,
            [("Fire Damage".to_string(), false), ("Fortify Archery".to_string(), false), ("Waterbreathing".to_string(), true)],
            "every effect with a name, sorted; a fired or aimed one, and one a mod changed to fired, are not marked as working while worn; a nameless one is left out"
        );
        let plain = ArmourCatalog::open(&data, &["Skyrim.esm".to_string()]);
        let worn: Vec<String> = plain.magic_effects(None).into_iter().filter(|e| e.worn).map(|e| e.name).collect();
        assert_eq!(worn, ["Fortify Archery", "Waterbreathing"], "the ones that work while worn");
        // The enchantments armour can have: a constant effect on the wearer, with their effects; one with no name is named by its editor ID.
        let enchantments: Vec<(String, Vec<(String, f32)>)> =
            catalog.worn_enchantments(None).into_iter().map(|(_, e)| (e.name, e.effects.into_iter().map(|f| (f.name, f.magnitude)).collect())).collect();
        assert_eq!(
            enchantments,
            [("Archery and Breath".to_string(), vec![("Fortify Archery".to_string(), 25.0), ("Waterbreathing".to_string(), 10.0)]), ("EnchNoName".to_string(), vec![("Waterbreathing".to_string(), 1.0)])]
        );
        let items: Vec<(String, ItemKind)> = catalog.ingredient_choices(None).into_iter().map(|c| (c.name, c.kind)).collect();
        assert_eq!(
            items,
            [("Blue Mountain Flower".to_string(), ItemKind::Ingredient), ("Ebony Strips".to_string(), ItemKind::Misc), ("Iron Ingot".to_string(), ItemKind::Misc), ("leather".to_string(), ItemKind::Misc)],
            "miscellaneous items and ingredients with a name, sorted without regard to case"
        );
    }

    #[test]
    fn a_group_can_leave_a_slot_and_its_addons_move_to_copies_that_take_the_slots_it_is_given_instead() {
        let data = temp_dir("group_slots").join("Data");
        std::fs::create_dir_all(&data).unwrap();
        let slot = |n: u32| 1u32 << (n - 30);
        // A belt on slot 47 (back) and a cape on slot 46, each with one addon that has its own slots and model.
        let arma = |form: u32, edid: &str, slots: u32, model: &str| {
            record(b"ARMA", form, &[sub(b"EDID", &zstr(edid)), sub(b"BOD2", &[id(slots), id(1)].concat()), sub(b"RNAM", &id(0x19)), sub(b"MOD3", &zstr(model)), sub(b"MOD2", &zstr(model))], false)
        };
        let skyrim = plugin(
            FLAG_MASTER,
            &[],
            &[
                group(b"ARMA", &[arma(0x100, "BeltAA", slot(47), "Armor\\Belt_1.nif"), arma(0x101, "CapeAA", slot(46), "Armor\\Cape_1.nif")]),
                group(b"ARMO", &[armo_rec(0x200, "Belt", Some(&zstr("Belt")), slot(47), &[0x100]), armo_rec(0x201, "Cape", Some(&zstr("Cape")), slot(46), &[0x101])]),
            ],
        );
        write(&data, "Skyrim.esm", &skyrim);
        let catalog = ArmourCatalog::open(&data, &["Skyrim.esm".to_string()]);
        let key = |id: u32| FormKey { plugin: "Skyrim.esm".into(), id };
        let spec = |slots: Option<u32>| GroupSpec {
            object_id: 0x800,
            editor_id: "Backpacker".into(),
            name: "Backpacker".into(),
            pieces: vec![key(0x200), key(0x201)],
            value: None,
            weight: None,
            armour_rating: None,
            enchantment: None,
            recipe: None,
            tempering: None,
            slots,
            model: None,
        };
        let read = |plugin: &GroupPlugin| {
            write(&data, "Arcanaeum Group Test.esp", &plugin.bytes);
            PluginFile::open(data.join("Arcanaeum Group Test.esp")).unwrap()
        };
        let first_u32 = |r: &Record, k: &[u8; 4]| r.subrecords().find(|s| s.is(k)).and_then(|s| s.u32());
        // As the pieces are: nothing is copied, the armour lists the originals' addons, and takes both slots.
        let plain = read(&catalog.group_plugin(&[spec(None)], "x").unwrap());
        assert!(!plain.has_group(b"ARMA"));
        let armo = &plain.records(b"ARMO").unwrap().records[0];
        assert_eq!(armo.subrecords().filter(|s| s.is(b"MODL")).filter_map(|s| s.u32()).collect::<Vec<_>>(), [0x100, 0x101]);
        assert_eq!(first_u32(armo, b"BOD2"), Some(slot(46) | slot(47)));
        // The group leaves slot 47 for slot 48 (so a backpack can have 47): the belt's addon lost a slot, so it is copied with 48; the cape's
        // is as it was.
        let moved = read(&catalog.group_plugin(&[spec(Some(slot(46) | slot(48)))], "x").unwrap());
        let copies = moved.records(b"ARMA").unwrap().records;
        assert_eq!(copies.len(), 1, "only the addon that lost a slot is copied");
        let (copy, own) = (&copies[0], moved.masters.len() as u32);
        assert_eq!(copy.editor_id().as_deref(), Some("BackpackerAddon1"));
        assert_eq!(copy.form_id, (own << 24) | 0x801, "an ID the group's own records do not use");
        assert_eq!(first_u32(copy, b"BOD2"), Some(slot(48)));
        assert_eq!(copy.subrecords().find(|s| s.is(b"MOD3")).map(|s| s.string()).as_deref(), Some("Armor\\Belt_1.nif"), "the same model");
        assert_eq!(copy.subrecords().find(|s| s.is(b"BOD2")).map(|s| s.data[4..].to_vec()), Some(id(1)), "the armour type stays");
        let armo = &moved.records(b"ARMO").unwrap().records[0];
        assert_eq!(armo.subrecords().filter(|s| s.is(b"MODL")).filter_map(|s| s.u32()).collect::<Vec<_>>(), [(own << 24) | 0x801, 0x101], "the copy of the belt's addon, then the cape's own");
        assert_eq!(first_u32(armo, b"BOD2"), Some(slot(46) | slot(48)), "the armour takes the slots it is given");
        // Read as an armour catalog, with the plugin last, the group is on its slots and the original belt is as it was.
        let after = ArmourCatalog::open(&data, &["Skyrim.esm", "Arcanaeum Group Test.esp"].map(String::from));
        let group = after.armours_in("Arcanaeum Group Test.esp", None).unwrap().remove(0);
        assert_eq!(group.slots, slot(46) | slot(48));
        assert!(group.female.models.iter().any(|m| m.contains("belt_1.nif")), "{:?}", group.female.models);
        let belt = after.armours_in("Skyrim.esm", None).unwrap().into_iter().find(|a| a.editor_id == "Belt").unwrap();
        assert_eq!(belt.slots, slot(47), "the original belt still takes slot 47");
        // Only adding a slot gives it to every addon, so both are copied.
        let more = read(&catalog.group_plugin(&[spec(Some(slot(46) | slot(47) | slot(60)))], "x").unwrap());
        let copies = more.records(b"ARMA").unwrap().records;
        assert_eq!(copies.iter().map(|c| first_u32(c, b"BOD2").unwrap()).collect::<Vec<_>>(), [slot(47) | slot(60), slot(46) | slot(60)]);
        // Leaving a slot with nowhere for the addon that was on it to go is said, and so is no slot at all.
        let err = catalog.group_plugin(&[spec(Some(slot(46)))], "x").unwrap_err();
        assert!(format!("{err:#}").contains("BeltAA") && format!("{err:#}").contains("no slot"), "{err:#}");
        assert!(catalog.group_plugin(&[spec(Some(0))], "x").is_err());
    }

    #[test]
    fn a_group_with_a_merged_model_has_one_addon_with_the_merged_model_and_all_the_texture_swaps() {
        let data = temp_dir("group_merged").join("Data");
        std::fs::create_dir_all(&data).unwrap();
        let slot = |n: u32| 1u32 << (n - 30);
        let swap = |shape: &str, txst: u32, index: i32| {
            let mut v = 1u32.to_le_bytes().to_vec();
            v.extend_from_slice(&(shape.len() as u32).to_le_bytes());
            v.extend_from_slice(shape.as_bytes());
            v.extend_from_slice(&txst.to_le_bytes());
            v.extend_from_slice(&index.to_le_bytes());
            v
        };
        // A belt (slot 47) with a texture swap on its shape "Strap", and a cape (slot 46) with one on its shape "Strap" too.
        let arma = |form: u32, edid: &str, slots: u32, model: &str, alt: Vec<u8>| {
            record(
                b"ARMA",
                form,
                &[sub(b"EDID", &zstr(edid)), sub(b"BOD2", &[id(slots), id(1)].concat()), sub(b"RNAM", &id(0x19)), sub(b"MOD3", &zstr(model)), sub(b"MO3S", &alt), sub(b"MOD2", &zstr(model))],
                false,
            )
        };
        let skyrim = plugin(
            FLAG_MASTER,
            &[],
            &[
                group(b"ARMA", &[arma(0x100, "BeltAA", slot(47), "Armor\\Belt_1.nif", swap("Strap", 0x700, 0)), arma(0x101, "CapeAA", slot(46), "Armor\\Cape_1.nif", swap("Strap", 0x701, 2))]),
                group(b"ARMO", &[armo_rec(0x200, "Belt", Some(&zstr("Belt")), slot(47), &[0x100]), armo_rec(0x201, "Cape", Some(&zstr("Cape")), slot(46), &[0x101])]),
            ],
        );
        write(&data, "Skyrim.esm", &skyrim);
        let catalog = ArmourCatalog::open(&data, &["Skyrim.esm".to_string()]);
        let key = |id: u32| FormKey { plugin: "Skyrim.esm".into(), id };
        let shape = |file: usize, name: &str, new_name: &str, index: u32| crate::nif::MergedShape { file, name: name.into(), new_name: new_name.into(), index };
        let spec = |slots: Option<u32>| GroupSpec {
            object_id: 0x800,
            editor_id: "Backpacker".into(),
            name: "Backpacker".into(),
            pieces: vec![key(0x200), key(0x201)],
            value: None,
            weight: None,
            armour_rating: None,
            enchantment: None,
            recipe: None,
            tempering: None,
            slots,
            // The belt's shape was first and kept its name; the cape's was renamed, and is the third shape of the merged file.
            model: Some(GroupModel {
                female: Some(MergedBody { path: "meshes/arcanaeum/groups/x/backpacker_1.nif".into(), shapes: vec![shape(0, "Strap", "Strap", 0), shape(1, "Strap", "Strap_2", 2)] }),
                male: None,
            }),
        };
        let read = |plugin: &GroupPlugin| {
            write(&data, "Arcanaeum Group Test.esp", &plugin.bytes);
            PluginFile::open(data.join("Arcanaeum Group Test.esp")).unwrap()
        };
        let first_u32 = |r: &Record, k: &[u8; 4]| r.subrecords().find(|s| s.is(k)).and_then(|s| s.u32());
        // The models to merge, one per addon for the default race, in the order of the pieces.
        let models = catalog.group_models(&[key(0x200), key(0x201)]).unwrap();
        assert_eq!(models.iter().map(|m| (m.piece, m.female.as_str(), m.male.as_str())).collect::<Vec<_>>(), [(0, "meshes/Armor/Belt_1.nif", "meshes/Armor/Belt_1.nif"), (1, "meshes/Armor/Cape_1.nif", "meshes/Armor/Cape_1.nif")]);
        let file = read(&catalog.group_plugin(&[spec(None)], "x").unwrap());
        let addons = file.records(b"ARMA").unwrap().records;
        assert_eq!(addons.len(), 1, "one addon for the whole group");
        let (addon, own) = (&addons[0], file.masters.len() as u32);
        assert_eq!(addon.editor_id().as_deref(), Some("BackpackerAddon"));
        assert_eq!(addon.subrecords().find(|s| s.is(b"MOD3")).map(|s| s.string()).as_deref(), Some("arcanaeum\\groups\\x\\backpacker_1.nif"), "the merged model for a woman");
        assert_eq!(addon.subrecords().find(|s| s.is(b"MOD2")).map(|s| s.string()).as_deref(), Some("Armor\\Belt_1.nif"), "a body with no merged model keeps the first piece's");
        assert_eq!(first_u32(addon, b"RNAM"), Some(0x19), "worn by the same races");
        assert_eq!(first_u32(addon, b"BOD2"), Some(slot(46) | slot(47)), "the slots of the pieces, in the one addon");
        // The texture swaps of both pieces are there, each on its shape in the merged file.
        let alts = addon.subrecords().find(|s| s.is(b"MO3S")).unwrap().data.to_vec();
        let mut at = 4;
        let mut found = Vec::new();
        for _ in 0..u32_le(&alts, 0) {
            let len = u32_le(&alts, at) as usize;
            let name = String::from_utf8(alts[at + 4..at + 4 + len].to_vec()).unwrap();
            found.push((name, u32_le(&alts, at + 4 + len), u32_le(&alts, at + 8 + len) as i32));
            at += 12 + len;
        }
        assert_eq!(found, [("Strap".to_string(), 0x700, 0), ("Strap_2".to_string(), 0x701, 2)]);
        let armo = &file.records(b"ARMO").unwrap().records[0];
        assert_eq!(armo.subrecords().filter(|s| s.is(b"MODL")).filter_map(|s| s.u32()).collect::<Vec<_>>(), [(own << 24) | 0x801], "the armour lists the one addon");
        assert_eq!(first_u32(armo, b"BOD2"), Some(slot(46) | slot(47)));
        // The group's own slots are the addon's and the armour's, whatever the pieces had: one model, so nothing is moved.
        let file = read(&catalog.group_plugin(&[spec(Some(slot(46) | slot(60)))], "x").unwrap());
        assert_eq!(first_u32(&file.records(b"ARMA").unwrap().records[0], b"BOD2"), Some(slot(46) | slot(60)));
        assert_eq!(first_u32(&file.records(b"ARMO").unwrap().records[0], b"BOD2"), Some(slot(46) | slot(60)));
        // Read as an armour catalog, with the plugin last, the group is worn as the merged model.
        let after = ArmourCatalog::open(&data, &["Skyrim.esm", "Arcanaeum Group Test.esp"].map(String::from));
        let worn = after.armours_in("Arcanaeum Group Test.esp", None).unwrap().remove(0);
        assert_eq!(worn.female.models, ["meshes/arcanaeum/groups/x/backpacker_1.nif"]);
        assert_eq!(worn.slots, slot(46) | slot(60));
        // A piece with no addon for the default race can't be merged, and it is said.
        let bad = plugin(FLAG_MASTER, &[], &[group(b"ARMA", &[record(b"ARMA", 0x100, &[sub(b"EDID", &zstr("X")), sub(b"RNAM", &id(0x13740)), sub(b"MOD3", &zstr("a.nif"))], false)]), group(b"ARMO", &[armo_rec(0x200, "A", Some(&zstr("A")), slot(47), &[0x100])])]);
        write(&data, "Skyrim.esm", &bad);
        let none = ArmourCatalog::open(&data, &["Skyrim.esm".to_string()]);
        let mut one = spec(None);
        one.pieces = vec![key(0x200)];
        assert!(format!("{:#}", none.group_plugin(&[one], "x").unwrap_err()).contains("default race"));
    }

    #[test]
    fn reads_an_armours_stats_keywords_and_enchantment() {
        let data = temp_dir("arm_stats").join("Data");
        std::fs::create_dir_all(&data).unwrap();
        let f32b = |v: f32| v.to_le_bytes().to_vec();
        let armo = |form: u32, edid: &str, kind: u32, rating: i32, keywords: &[u32], ench: Option<u32>| {
            let mut subs = vec![
                sub(b"EDID", &zstr(edid)),
                sub(b"FULL", &zstr(edid)),
                sub(b"BOD2", &[id(0b100), id(kind)].concat()),
                sub(b"DATA", &[id(125), f32b(28.5)].concat()),
                sub(b"DNAM", &rating.to_le_bytes()),
                sub(b"KSIZ", &id(keywords.len() as u32)),
                sub(b"KWDA", &keywords.iter().flat_map(|k| id(*k)).collect::<Vec<_>>()),
            ];
            if let Some(e) = ench {
                subs.push(sub(b"EITM", &id(e)));
            }
            record(b"ARMO", form, &subs, false)
        };
        let effect = |mgef: u32, magnitude: f32, duration: u32| [sub(b"EFID", &id(mgef)), sub(b"EFIT", &[f32b(magnitude), id(0), id(duration)].concat())];
        let [efid, efit] = effect(0x500, 15.0, 0);
        let ench = record(b"ENCH", 0x400, &[sub(b"EDID", &zstr("EnchSneak")), efid, efit], false);
        let modp = plugin(
            0,
            &[],
            &[
                group(b"KYWD", &[record(b"KYWD", 0x300, &[sub(b"EDID", &zstr("ArmorMaterialIron"))], false)]),
                group(b"MGEF", &[record(b"MGEF", 0x500, &[sub(b"EDID", &zstr("FortifySneak")), sub(b"FULL", &zstr("Fortify Sneak"))], false)]),
                group(b"ENCH", &[ench]),
                group(b"ARMO", &[armo(0x200, "Plate", 1, 2500, &[0x300, 0x999], Some(0x400)), armo(0x201, "Robe", 2, 0, &[], None)]),
            ],
        );
        write(&data, "Stats.esp", &modp);
        let catalog = ArmourCatalog::open(&data, &["Stats.esp".to_string()]);
        assert!(catalog.problems().is_empty(), "{:?}", catalog.problems());
        assert!(catalog.has_plugin("stats.ESP") && !catalog.has_plugin("Other.esp"));
        let armours = catalog.armours_in("Stats.esp", None).unwrap();
        let by = |n: &str| armours.iter().find(|a| a.editor_id == n).unwrap();
        let plate = &by("Plate").stats;
        assert_eq!(plate.kind, Some(ArmourKind::Heavy));
        assert_eq!((plate.rating, plate.weight, plate.value), (25.0, 28.5, 125));
        // A keyword with no record is still named, by its ID.
        assert_eq!(plate.keywords, ["ArmorMaterialIron", "000999"]);
        let ench = plate.enchantment.as_ref().unwrap();
        assert_eq!(ench.name, "EnchSneak", "an enchantment with no name of its own is named by its editor ID");
        assert_eq!(ench.effects, [EnchantEffect { name: "Fortify Sneak".into(), effect: FormKey { plugin: "stats.esp".into(), id: 0x500 }, magnitude: 15.0, area: 0, duration: 0 }]);
        let robe = &by("Robe").stats;
        assert_eq!(robe.kind, Some(ArmourKind::Clothing));
        assert!(robe.keywords.is_empty() && robe.enchantment.is_none());
    }

    #[test]
    fn reads_the_weapons_a_character_holds_and_the_last_plugin_to_change_one_wins() {
        let data = temp_dir("weap_stats").join("Data");
        std::fs::create_dir_all(&data).unwrap();
        let f32b = |v: f32| v.to_le_bytes().to_vec();
        let weap = |form: u32, edid: &str, name: &str, kind: u8, damage: u16, speed: f32, reach: f32, keywords: &[u32]| {
            let mut dnam = vec![0u8; 100];
            dnam[0] = kind;
            dnam[4..8].copy_from_slice(&speed.to_le_bytes());
            dnam[8..12].copy_from_slice(&reach.to_le_bytes());
            let data = [id(10), f32b(2.0), damage.to_le_bytes().to_vec()].concat();
            record(
                b"WEAP",
                form,
                &[
                    sub(b"EDID", &zstr(edid)),
                    sub(b"FULL", &zstr(name)),
                    sub(b"MODL", &zstr(&format!("Weapons\\Iron\\{edid}.nif"))),
                    sub(b"DATA", &data),
                    sub(b"DNAM", &dnam),
                    sub(b"CRDT", &[2u8, 0, 0, 0, 0, 0, 0, 0].to_vec()),
                    sub(b"KWDA", &keywords.iter().flat_map(|k| id(*k)).collect::<Vec<_>>()),
                ],
                false,
            )
        };
        let base = plugin(
            0,
            &[],
            &[
                group(b"KYWD", &[record(b"KYWD", 0x300, &[sub(b"EDID", &zstr("WeapMaterialIron"))], false)]),
                group(b"WEAP", &[weap(0x200, "IronDagger", "Iron Dagger", 2, 4, 1.3, 0.7, &[0x300]), weap(0x201, "IronGreatsword", "Iron Greatsword", 5, 15, 0.7, 1.3, &[])]),
            ],
        );
        write(&data, "Base.esp", &base);
        // A later plugin changes the dagger's damage.
        let later = plugin(0, &["Base.esp"], &[group(b"WEAP", &[weap(0x0000_0200, "IronDagger", "Iron Dagger", 2, 9, 1.3, 0.7, &[])])]);
        write(&data, "Later.esp", &later);
        let catalog = ArmourCatalog::open(&data, &["Base.esp".to_string(), "Later.esp".to_string()]);
        let key = |id| FormKey { plugin: "base.esp".into(), id };
        // In the order asked for; an armour's key, or a torch's, has no weapon record and is left out.
        let weapons = catalog.weapons_for(&[key(0x201), key(0x999), key(0x200)], None);
        assert_eq!(weapons.len(), 2);
        let sword = &weapons[0];
        assert_eq!(sword.label(), "Iron Greatsword");
        assert_eq!(sword.model.as_deref(), Some("meshes/weapons/iron/irongreatsword.nif"));
        assert_eq!(sword.stats.kind, Some(WeaponKind::TwoHandSword));
        assert!(sword.stats.kind.unwrap().two_handed());
        assert_eq!((sword.stats.damage, sword.stats.speed, sword.stats.reach, sword.stats.crit_damage), (15, 0.7, 1.3, 2));
        let dagger = &weapons[1];
        assert_eq!(dagger.stats.kind, Some(WeaponKind::OneHandDagger));
        assert!(!dagger.stats.kind.unwrap().two_handed());
        assert_eq!(dagger.stats.damage, 9, "the later plugin's version wins");
        assert_eq!(dagger.plugin, "Later.esp");
        assert_eq!(dagger.defined_in, "Base.esp");
        assert_eq!((dagger.stats.value, dagger.stats.weight), (10, 2.0));

        assert_eq!(catalog.plugins_with_weapons(), [("Base.esp".to_string(), 2), ("Later.esp".to_string(), 1)]);
        let names: Vec<_> = catalog.weapons_in("base.esp", None).unwrap().into_iter().map(|w| (w.key.id, w.stats.damage)).collect();
        assert_eq!(names, [(0x200, 4), (0x201, 15)], "by name, each as that plugin has it");
        assert!(catalog.weapons_in("Nope.esp", None).is_err());
    }

    #[test]
    fn lists_the_armours_of_a_plugin_with_names_models_and_slots() {
        let (data, catalog) = install("arm_basic");
        assert!(catalog.problems().is_empty(), "{:?}", catalog.problems());
        assert_eq!(catalog.plugins_with_armours(), [("Skyrim.esm".to_string(), 3), ("Mod.esp".to_string(), 3)]);
        let resolver = AssetResolver::new(&data, []);
        let vanilla = catalog.armours_in("skyrim.esm", Some(&resolver)).unwrap();
        let by = |n: &str| vanilla.iter().find(|a| a.editor_id == n).unwrap_or_else(|| panic!("{n}"));
        // Names come from the string table; the Argonian armature is left out; the override
        // by Mod.esp wins the armature, so the vanilla armour is now worn as the refitted model.
        let iron = by("ArmorIron");
        assert_eq!(iron.name.as_deref(), Some("Iron Armor"));
        assert_eq!(iron.female.models, ["meshes/armor/iron/f/unp_cuirass_1.nif"]);
        // Men wear the armature's other model: the refit only changed the female one.
        assert_eq!(iron.male.models, ["meshes/armor/iron/m/cuirass_1.nif"]);
        assert_eq!(iron.models_for(BodySex::Male), &iron.male);
        assert_eq!(iron.models_for(BodySex::Female), &iron.female);
        assert_eq!(iron.slot_names(), ["Body"]);
        assert!(!iron.is_override());
        assert_eq!(iron.defined_in, "Skyrim.esm");
        // No female model: the male one. A listed armature no plugin has is counted.
        let odd = by("ArmorOdd");
        assert_eq!(odd.female.models, ["meshes/armor/misc/male_1.nif"]);
        assert_eq!(odd.male.models, ["meshes/armor/misc/male_1.nif"]);
        assert_eq!(odd.missing_armatures, 1);
        assert_eq!(odd.slot_names(), ["Hands"]);
        // Only a beast armature: used rather than leaving the armour empty.
        assert_eq!(by("ArmorBeastOnly").female.models, ["meshes/armor/iron/arg/cuirass_1.nif"]);
        // A model for women only is what men get too, rather than nothing.
        assert_eq!(by("ArmorBeastOnly").male.models, ["meshes/armor/iron/arg/cuirass_1.nif"]);
        // Sorted by name.
        let labels: Vec<_> = vanilla.iter().map(|a| a.label().to_string()).collect();
        assert_eq!(labels, ["Beast Armor", "Iron Armor", "Odd Armor"]);
    }

    #[test]
    fn a_mods_own_and_overridden_armours_are_told_apart() {
        let (data, catalog) = install("arm_mod");
        let resolver = AssetResolver::new(&data, []);
        let modp = catalog.armours_in("Mod.esp", Some(&resolver)).unwrap();
        assert_eq!(modp.len(), 3);
        let own = modp.iter().find(|a| a.editor_id == "ModArmour").unwrap();
        assert_eq!(own.name.as_deref(), Some("Mod Armour"), "an inline name in a plugin that isn't localized");
        assert_eq!(own.female.models, ["meshes/mod/new_1.nif"]);
        assert!(!own.is_override());
        let over = modp.iter().find(|a| a.editor_id == "ArmorIron").unwrap();
        assert!(over.is_override());
        assert_eq!(over.defined_in, "Skyrim.esm");
        assert_eq!(over.name.as_deref(), Some("Iron Armor"), "an override in a plugin that isn't localized has the name inline");
        assert_eq!(over.plugin, "Mod.esp");
        let odd = modp.iter().find(|a| a.editor_id == "ArmorOdd").unwrap();
        assert_eq!(odd.name, None, "control characters are not a name");
        assert_eq!(odd.label(), "ArmorOdd");
    }

    #[test]
    fn without_a_resolver_localized_names_fall_back_to_the_editor_id() {
        let (_, catalog) = install("arm_noname");
        let vanilla = catalog.armours_in("Skyrim.esm", None).unwrap();
        let iron = vanilla.iter().find(|a| a.editor_id == "ArmorIron").unwrap();
        assert_eq!(iron.name, None);
        assert_eq!(iron.label(), "ArmorIron");
    }

    #[test]
    fn search_finds_by_name_or_editor_id_and_reports_each_armour_once() {
        let (data, catalog) = install("arm_search");
        let resolver = AssetResolver::new(&data, []);
        let found = catalog.search("iron", Some(&resolver));
        // Mod.esp comes first (it loads last and wins), and the vanilla armour isn't listed twice.
        let iron: Vec<_> = found.iter().filter(|a| a.editor_id == "ArmorIron").collect();
        assert_eq!(iron.len(), 1);
        assert_eq!(iron[0].plugin, "Mod.esp");
        assert!(catalog.search("MOD ARMOUR", Some(&resolver)).iter().any(|a| a.editor_id == "ModArmour"));
        assert!(catalog.search("nothing like this", Some(&resolver)).is_empty());
    }

    #[test]
    fn unreadable_plugins_and_unknown_names_are_skipped_and_reported() {
        let (data, _) = install("arm_bad");
        std::fs::write(data.join("Broken.esp"), b"not a plugin at all, just text").unwrap();
        let order = ["Skyrim.esm", "Broken.esp", "Gone.esp", "Mod.esp"].map(String::from);
        let catalog = ArmourCatalog::open(&data, &order);
        assert_eq!(catalog.problems().len(), 1, "{:?}", catalog.problems());
        assert!(catalog.problems()[0].contains("Broken.esp"));
        assert!(catalog.armours_in("Gone.esp", None).is_err());
        assert_eq!(catalog.plugins_with_armours().len(), 2);
    }

    #[test]
    fn string_tables_and_paths_are_read_defensively() {
        assert!(parse_strings(b"").is_none());
        assert!(parse_strings(&[255, 255, 255, 255, 0, 0, 0, 0]).is_none());
        let mut t = 1u32.to_le_bytes().to_vec();
        t.extend_from_slice(&[0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]); // id 1 at offset 0, then no data
        assert!(parse_strings(&t).is_none(), "an unterminated string is a bad table, not a panic");
        assert_eq!(game_path("Armor\\Iron\\F\\C_1.nif"), "meshes/armor/iron/f/c_1.nif");
        assert_eq!(game_path("meshes\\x.nif"), "meshes/x.nif");
    }

    fn nif_with(parts: &[u16]) -> crate::nif::Nif {
        crate::nif::Nif {
            meshes: vec![crate::nif::Mesh { name: "Strap".into(), skinned: true, body_parts: parts.to_vec(), ..Default::default() }],
            ..Default::default()
        }
    }

    #[test]
    fn a_model_on_another_slot_than_its_armature_is_reported() {
        let slot = |n: u32| 1u32 << (n - 30);
        // The case that made a moved armour invisible: the plugin says 55, the model still says 54.
        let p = partition_problems("meshes/x/strap_1.nif", slot(55), &nif_with(&[54]));
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(p[0].contains("'Strap' is on slot 54") && p[0].contains("worn on slot 55") && p[0].contains("won't draw"), "{p:?}");
        // Matching slots, a pair of boots with one partition that fits, head parts numbered 130+,
        // an armature that gives no slots, a shape with no partitions, an armour on several slots.
        assert!(partition_problems("m", slot(54), &nif_with(&[54])).is_empty());
        assert!(partition_problems("m", slot(37), &nif_with(&[38, 37])).is_empty());
        assert!(partition_problems("m", slot(31), &nif_with(&[131])).is_empty());
        assert!(partition_problems("m", 0, &nif_with(&[54])).is_empty());
        assert!(partition_problems("m", slot(55), &nif_with(&[])).is_empty());
        assert!(partition_problems("m", slot(32) | slot(55), &nif_with(&[55])).is_empty());
        // Numbers that aren't biped slots (dismemberment-only parts) say nothing either way.
        assert!(partition_problems("m", slot(55), &nif_with(&[7])).is_empty());
        assert_eq!(slot_of_part(54), Some(54));
        assert_eq!(slot_of_part(142), Some(42));
        assert_eq!(slot_of_part(99), None);
    }

    #[test]
    fn the_catalog_keeps_each_armatures_slots_beside_its_model() {
        let data = temp_dir("arm_model_slots").join("Data");
        std::fs::create_dir_all(&data).unwrap();
        let skirt = record(b"ARMA", 0x100, &[sub(b"EDID", &zstr("SkirtAA")), sub(b"RNAM", &id(0x19)), sub(b"MOD3", &zstr("A\\skirt_1.nif")), sub(b"BOD2", &[id(1 << 18), id(1)].concat())], false);
        let plain = record(b"ARMA", 0x101, &[sub(b"EDID", &zstr("PlainAA")), sub(b"RNAM", &id(0x19)), sub(b"MOD3", &zstr("A\\plain_1.nif"))], false);
        let armo = armo_rec(0x200, "Skirt", None, 1 << 18, &[0x100, 0x101]);
        write(&data, "T.esp", &plugin(0, &[], &[group(b"ARMA", &[skirt, plain]), group(b"ARMO", &[armo])]));
        let catalog = ArmourCatalog::open(&data, &["T.esp".to_string()]);
        let a = &catalog.armours_in("T.esp", None).unwrap()[0];
        assert_eq!(a.female.models, ["meshes/a/skirt_1.nif", "meshes/a/plain_1.nif"]);
        assert_eq!(a.female.slots, [1 << 18, 0]);
    }

    fn alt_subrecord(entries: &[(&str, u32, i32)]) -> Vec<u8> {
        let mut d = (entries.len() as u32).to_le_bytes().to_vec();
        for (name, set, index) in entries {
            d.extend_from_slice(&(name.len() as u32).to_le_bytes());
            d.extend_from_slice(name.as_bytes());
            d.extend_from_slice(&set.to_le_bytes());
            d.extend_from_slice(&index.to_le_bytes());
        }
        d
    }

    #[test]
    fn an_armatures_texture_swaps_come_with_its_model() {
        let data = temp_dir("arm_alt").join("Data");
        std::fs::create_dir_all(&data).unwrap();
        let set = record(
            b"TXST",
            0x300,
            &[sub(b"EDID", &zstr("TSAlt")), sub(b"TX00", &zstr("armor\\x\\alt.dds")), sub(b"TX01", &zstr("armor\\x\\alt_n.dds")), sub(b"TX05", &zstr("cubemaps\\c.dds")), sub(b"TX02", &zstr("armor\\x\\alt_m.dds"))],
            false,
        );
        let alt = record(b"ARMA", 0x100, &[sub(b"EDID", &zstr("AltAA")), sub(b"RNAM", &id(0x19)), sub(b"MOD3", &zstr("x\\outfit_1.nif")), sub(b"MO3S", &alt_subrecord(&[("Outfit", 0x300, 1)]))], false);
        let base = record(b"ARMA", 0x101, &[sub(b"EDID", &zstr("BaseAA")), sub(b"RNAM", &id(0x19)), sub(b"MOD3", &zstr("x\\outfit_1.nif"))], false);
        let armos = [armo_rec(0x200, "Alt", None, 4, &[0x100]), armo_rec(0x201, "Base", None, 4, &[0x101])];
        write(&data, "T.esp", &plugin(0, &[], &[group(b"TXST", &[set]), group(b"ARMA", &[alt, base]), group(b"ARMO", &armos)]));
        let catalog = ArmourCatalog::open(&data, &["T.esp".to_string()]);
        let list = catalog.armours_in("T.esp", None).unwrap();
        let (alt, base) = (list.iter().find(|a| a.editor_id == "Alt").unwrap(), list.iter().find(|a| a.editor_id == "Base").unwrap());
        assert_eq!(alt.female.models, base.female.models, "the same model");
        assert!(base.female.alt_textures[0].is_empty());
        let swap = &alt.female.alt_textures[0];
        assert_eq!(swap.len(), 1);
        assert_eq!(swap[0].shape, "Outfit");
        // TX00 diffuse, TX01 normal, TX02 environment mask (nif slot 5), TX05 environment (nif slot 4).
        assert_eq!(swap[0].textures[0], "textures/armor/x/alt.dds");
        assert_eq!(swap[0].textures[1], "textures/armor/x/alt_n.dds");
        assert_eq!(swap[0].textures[5], "textures/armor/x/alt_m.dds");
        assert_eq!(swap[0].textures[4], "textures/cubemaps/c.dds");
        assert_eq!(swap[0].textures[2], "");
    }

    #[test]
    fn texture_swaps_change_only_the_named_shape_and_only_the_slots_they_give() {
        let shape = |name: &str| crate::nif::Mesh { name: name.into(), textures: vec!["a.dds".into(), "a_n.dds".into()], ..Default::default() };
        let mut nif = crate::nif::Nif { meshes: vec![shape("Outfit"), shape("Boots")], ..Default::default() };
        let mut textures = vec![String::new(); 8];
        textures[0] = "textures/alt.dds".into();
        apply_alternate_textures(&mut nif, &[AltTexture { shape: "outfit".into(), textures }]);
        assert_eq!(nif.meshes[0].textures[0], "textures/alt.dds");
        assert_eq!(nif.meshes[0].textures[1], "a_n.dds", "a slot the swap leaves empty is kept");
        assert_eq!(nif.meshes[0].textures.len(), 8);
        assert_eq!(nif.meshes[1].textures, ["a.dds", "a_n.dds"], "another shape is untouched");
    }

    #[test]
    fn damaged_swap_lists_do_not_panic() {
        let (data, _) = install("arm_alt_damaged");
        let file = PluginFile::open(data.join("Skyrim.esm")).unwrap();
        let good = alt_subrecord(&[("Shape", 0x300, 0), ("Other", 0x301, 1)]);
        assert_eq!(read_alt_refs(&file, &good).len(), 2);
        for cut in 0..good.len() {
            let _ = read_alt_refs(&file, &good[..cut]);
        }
        let mut huge = good.clone();
        huge[0..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(read_alt_refs(&file, &huge).len(), 2, "a count bigger than the data stops at the data");
        assert!(read_alt_refs(&file, &[]).is_empty());
    }

    #[test]
    fn a_saves_sex_is_a_body() {
        use crate::saves::Sex;
        assert_eq!(BodySex::from(Sex::Male), BodySex::Male);
        assert_eq!(BodySex::from(Sex::Female), BodySex::Female);
        assert_eq!(BodySex::from(Sex::Unknown(7)), BodySex::Female);
    }

    #[test]
    fn slot_names() {
        let a = Armour {
            key: FormKey { plugin: "a.esp".into(), id: 1 },
            plugin: "a.esp".into(),
            defined_in: "A.esp".into(),
            editor_id: "X".into(),
            name: None,
            slots: 0b100 | 0b1000 | (1 << 14),
            female: ModelSet::default(),
            male: ModelSet::default(),
            missing_armatures: 0,
            stats: ArmourStats::default(),
        };
        assert_eq!(a.slot_names(), ["Body", "Hands", "slot 44"]);
    }

    /// Read-only run over a real install, skipped unless `SKYPLUG_TEST_GAME_DIR` is set (see the
    /// crate README): every enabled plugin's armours, and whether the models they name exist.
    #[test]
    fn real_install_armours() {
        use crate::GamePaths;
        use crate::steam::{DEFAULT_APPID, GameInstall};
        let Some(dir) = std::env::var_os("SKYPLUG_TEST_GAME_DIR") else {
            eprintln!("SKYPLUG_TEST_GAME_DIR not set; skipping");
            return;
        };
        let prefix = std::env::var_os("SKYPLUG_TEST_PREFIX").map(std::path::PathBuf::from);
        let paths = GamePaths::new(&GameInstall::new(std::path::PathBuf::from(dir), prefix).unwrap(), DEFAULT_APPID);
        let started = std::time::Instant::now();
        let catalog = ArmourCatalog::for_game(&paths).unwrap();
        let resolver = AssetResolver::for_game(&paths).unwrap();
        eprintln!("catalog built in {:?}; problems: {:?}", started.elapsed(), catalog.problems());

        let plugins = catalog.plugins_with_armours();
        eprintln!("{} plugins with armour records, {} armatures", plugins.len(), catalog.armas.len());
        let (mut total, mut named, mut unnamed, mut no_models, mut missing_armatures) = (0, 0, 0, 0, 0);
        let (mut models, mut missing_files) = (0, Vec::new());
        let mut unnamed_by = std::collections::BTreeMap::new();
        for (name, _) in &plugins {
            for a in catalog.armours_in(name, Some(&resolver)).unwrap() {
                total += 1;
                if a.name.is_some() {
                    named += 1
                } else {
                    unnamed += 1;
                    *unnamed_by.entry(a.plugin.clone()).or_insert(0usize) += 1;
                }
                if a.female.models.is_empty() { no_models += 1 }
                missing_armatures += a.missing_armatures;
                for m in &a.female.models {
                    models += 1;
                    if resolver.resolve(m).is_none() {
                        missing_files.push(format!("{} / {} -> {m}", a.plugin, a.label()));
                    }
                }
            }
        }
        eprintln!("{total} armour records: {named} named, {unnamed} unnamed, {no_models} with no models, {missing_armatures} armatures not defined anywhere");
        eprintln!("unnamed, by plugin: {unnamed_by:?}");
        eprintln!("{models} model paths, {} not found as files:", missing_files.len());
        for m in missing_files.iter().take(12) {
            eprintln!("   {m}");
        }

        // The visibility rule against every armour's models: the game draws all of these, so
        // anything reported is either a real mistake in a mod or a flaw in the rule.
        let mut flagged: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        let mut checked = 0;
        for (name, _) in &plugins {
            for a in catalog.armours_in(name, Some(&resolver)).unwrap() {
                checked += a.female.models.len();
                for p in a.visibility_problems(BodySex::Female, &resolver) {
                    flagged.entry(a.plugin.clone()).or_default().push(format!("{}: {p}", a.label()));
                }
            }
        }
        // Texture swaps: how many armours have them, and do the textures they name exist?
        let (mut swapped, mut swap_paths, mut swap_missing) = (0, 0, Vec::new());
        for (name, _) in &plugins {
            for a in catalog.armours_in(name, Some(&resolver)).unwrap() {
                let swaps: Vec<&AltTexture> = a.female.alt_textures.iter().flatten().collect();
                swapped += usize::from(!swaps.is_empty());
                for alt in swaps {
                    for t in alt.textures.iter().filter(|t| !t.is_empty()) {
                        swap_paths += 1;
                        if resolver.resolve(t).is_none() {
                            swap_missing.push(format!("{} / {}: {t}", a.plugin, a.label()));
                        }
                    }
                }
            }
        }
        eprintln!("{swapped} armours swap textures; {swap_paths} swapped-in textures, {} not found:", swap_missing.len());
        for m in swap_missing.iter().take(6) {
            eprintln!("   {m}");
        }
        eprintln!("{checked} models checked against their armatures' slots; {} plugins have a mismatch:", flagged.len());
        for (plugin, v) in &flagged {
            eprintln!("  {plugin}: {}", v.len());
            for line in v.iter().take(3) {
                eprintln!("      {line}");
            }
        }

        let vanilla = catalog.armours_in("Skyrim.esm", Some(&resolver)).unwrap();
        let iron = vanilla.iter().find(|a| a.editor_id == "ArmorIronCuirass").expect("the iron cuirass");
        eprintln!("iron cuirass: {:?} slots {:?} models {:?}", iron.name, iron.slot_names(), iron.female.models);
        assert_eq!(iron.name.as_deref(), Some("Iron Armor"));
        assert!(!iron.female.models.is_empty());
        assert!(vanilla.len() > 2000);
        assert!(named * 10 > total * 9, "most armours should have names");
    }
}
