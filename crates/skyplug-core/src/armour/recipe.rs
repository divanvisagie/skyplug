//! Forge recipes (Arcanaeum ADR-0051): what the load order says an armour is made of at the forge, so a group can start with the sum of
//! its pieces' and the user can change it.
//!
//! A recipe is a construct-object record (`COBJ`): the components (`CNTO`: item and count), the item it makes (`CNAM`), where (`BNAM`, a
//! workbench keyword) and how many (`NAM1`). Only the forge's recipes count here; tempering at the grindstone and the workbench has
//! recipes of its own for the same armour. Conditions on a recipe (the perk that unlocks it) are not read.

use super::*;

/// The workbench keyword of the smithing forge, `CraftingSmithingForge`, in Skyrim.esm.
pub const FORGE_PLUGIN: &str = "Skyrim.esm";
pub const FORGE_KEYWORD: u32 = 0x088105;
/// The armour workbench, `CraftingSmithingArmorTable`, where armour is improved (tempered).
pub const ARMOUR_TABLE_KEYWORD: u32 = 0x0ADB78;

/// One component of a recipe.
#[derive(Debug, Clone, PartialEq)]
pub struct Ingredient {
    /// The item (an ingot, a hide, an armour), by the plugin that defines it.
    pub item: FormKey,
    /// Its name, or its editor ID if it has none.
    pub name: String,
    pub count: u32,
}

/// What an armour is made of at the forge.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Recipe {
    pub ingredients: Vec<Ingredient>,
    /// How many of the armour one go makes (nearly always 1).
    pub created: u32,
}

/// Record types an ingredient can be.
const ITEM_GROUPS: [&[u8; 4]; 10] = [b"MISC", b"INGR", b"ALCH", b"ARMO", b"WEAP", b"AMMO", b"BOOK", b"KEYM", b"SLGM", b"SCRL"];

struct Raw {
    created: FormKey,
    forge: bool,
    parts: Vec<(FormKey, u32)>,
    count: u32,
}

impl ArmourCatalog {
    /// The forge recipe of every armour (or anything else) that has one, as the load order leaves it: a later plugin that changes a recipe
    /// wins, and one that moves it off the forge takes it away. `resolver` finds the string tables for the ingredients' names.
    pub fn forge_recipes(&self, resolver: Option<&AssetResolver>) -> HashMap<FormKey, Recipe> {
        self.recipes_at(FORGE_KEYWORD, resolver)
    }

    /// The recipe of every armour at the armour workbench: what improving it takes. Its recipe "makes" the armour itself, from the
    /// material that tempers it (one leather, one ingot).
    pub fn tempering_recipes(&self, resolver: Option<&AssetResolver>) -> HashMap<FormKey, Recipe> {
        self.recipes_at(ARMOUR_TABLE_KEYWORD, resolver)
    }

    /// The recipes at one of Skyrim.esm's workbenches, by the keyword's ID.
    fn recipes_at(&self, bench: u32, resolver: Option<&AssetResolver>) -> HashMap<FormKey, Recipe> {
        let mut raws: HashMap<FormKey, Raw> = HashMap::new();
        for plugin in &self.plugins {
            if !plugin.has_group(b"COBJ") {
                continue;
            }
            let Ok(list) = plugin.records(b"COBJ") else { continue };
            for r in &list.records {
                let (owner, id) = plugin.resolve(r.form_id);
                let key = |f: u32| {
                    let (plugin, id) = plugin.resolve(f);
                    FormKey { plugin, id }
                };
                let mut created = None;
                let (mut forge, mut count) = (false, 1u32);
                let mut parts: Vec<(FormKey, u32)> = Vec::new();
                for s in r.subrecords() {
                    match &s.kind {
                        b"CNAM" => created = s.u32().map(key),
                        b"BNAM" => forge = s.u32().map(key).is_some_and(|k| k.id == bench && k.plugin.eq_ignore_ascii_case(FORGE_PLUGIN)),
                        b"NAM1" => count = s.data.get(..2).map_or(1, |b| u16::from_le_bytes([b[0], b[1]]) as u32),
                        b"CNTO" => {
                            if let (Some(item), Some(n)) = (s.u32(), super::group::u32_at(s.data, 4)) {
                                parts.push((key(item), n));
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(created) = created {
                    raws.insert(FormKey { plugin: owner, id }, Raw { created, forge, parts, count });
                }
            }
        }
        // Per thing made, the forge recipe that comes last in the load order: the order the records were read in is lost in the map, so
        // read the plugins again in order for the winner of each.
        let mut winner: HashMap<FormKey, FormKey> = HashMap::new();
        for plugin in &self.plugins {
            if !plugin.has_group(b"COBJ") {
                continue;
            }
            let Ok(list) = plugin.records(b"COBJ") else { continue };
            for r in &list.records {
                let (owner, id) = plugin.resolve(r.form_id);
                let key = FormKey { plugin: owner, id };
                let Some(raw) = raws.get(&key) else { continue };
                if raw.forge {
                    winner.insert(raw.created.clone(), key);
                } else if winner.get(&raw.created) == Some(&key) {
                    winner.remove(&raw.created);
                }
            }
        }
        let mut wanted: std::collections::HashSet<FormKey> = std::collections::HashSet::new();
        for cobj in winner.values() {
            wanted.extend(raws[cobj].parts.iter().map(|(item, _)| item.clone()));
        }
        let names = self.item_names(&wanted, resolver);
        winner
            .into_iter()
            .map(|(made, cobj)| {
                let raw = &raws[&cobj];
                let ingredients = raw
                    .parts
                    .iter()
                    .map(|(item, count)| Ingredient { item: item.clone(), name: names.get(item).cloned().unwrap_or_else(|| format!("{:06X}", item.id)), count: *count })
                    .collect();
                (made, Recipe { ingredients, created: raw.count })
            })
            .collect()
    }

    /// The names of these items, from whichever kind of record each is (the last plugin's version wins).
    fn item_names(&self, wanted: &std::collections::HashSet<FormKey>, resolver: Option<&AssetResolver>) -> HashMap<FormKey, String> {
        let mut found: HashMap<FormKey, (String, Option<RawText>, String)> = HashMap::new();
        for plugin in &self.plugins {
            for label in ITEM_GROUPS {
                if !plugin.has_group(label) {
                    continue;
                }
                let Ok(list) = plugin.records(label) else { continue };
                for r in &list.records {
                    let (owner, id) = plugin.resolve(r.form_id);
                    let key = FormKey { plugin: owner, id };
                    if !wanted.contains(&key) {
                        continue;
                    }
                    let name = r.subrecords().find(|s| s.is(b"FULL")).map(|s| if plugin.is_localized() { s.u32().map(RawText::Id) } else { Some(RawText::Text(s.string())) });
                    found.insert(key, (plugin.name.clone(), name.flatten(), r.editor_id().unwrap_or_default()));
                }
            }
        }
        let mut tables = StringTables::new();
        found
            .into_iter()
            .map(|(key, (file, name, edid))| {
                let text = name.and_then(|n| self.text(&n, &file, resolver, &mut tables)).unwrap_or(edid);
                (key, text)
            })
            .collect()
    }
}
