//! Groups: new armours made of several armours' addons (Arcanaeum ADR-0051).
//!
//! An armour (`ARMO`) lists the addons (`ARMA`) it is worn as, and each addon has its own model and slots, so one armour can be worn as
//! the models of several others without any mesh being joined. [`ArmourCatalog::group_plugin`] writes a light plugin of such armours:
//! each is a copy of its first piece's record with a name and editor ID of its own, a new FormID, the addons of every piece, the union
//! of their slots and keywords, and stats that are the pieces' sums unless the group says otherwise. The enchantment is the group's own:
//! with a [`GroupEnchantment`] a new enchantment record (`ENCH`) of the given effects is written and the armour points at it; without
//! one the armour has none (the first piece's would be a wrong one). The plugin has to load after the plugins the pieces and the
//! effects come from, which are its masters.

use super::*;

/// One effect of a group's enchantment.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupEffect {
    /// The magic effect (`MGEF`), by the plugin that defines it.
    pub effect: FormKey,
    pub magnitude: f32,
    /// In feet; 0 for none.
    pub area: u32,
    /// In seconds; 0 for as long as the item is worn.
    pub duration: u32,
}

/// What a group is enchanted with: a new enchantment record. An armour's enchantment always takes effect while it is worn (constant
/// effect, on the wearer). Conditions an original effect had are not copied.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupEnchantment {
    /// The record's ID in the plugin, `0x800..=0xFFF`, apart from every group's and every other enchantment's.
    pub object_id: u32,
    pub editor_id: String,
    /// What the game shows before the effects; empty for none.
    pub name: String,
    pub effects: Vec<GroupEffect>,
}

/// One component of a group's forge recipe.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupIngredient {
    pub item: FormKey,
    pub count: u32,
}

/// A group's recipe: a construct-object record (`COBJ`) from these ingredients. As [`GroupSpec::recipe`] it makes one of the armour at the
/// smithing forge, with no conditions, so anyone at a forge can make it. As [`GroupSpec::tempering`] it is what improving the armour at
/// the armour workbench takes, with the two conditions every armour's has: an enchanted item needs the Arcane Blacksmith perk.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupRecipe {
    /// The record's ID in the plugin, `0x800..=0xFFF`, apart from every other record's.
    pub object_id: u32,
    pub editor_id: String,
    pub ingredients: Vec<GroupIngredient>,
}

/// One group: a new armour made of `pieces`.
#[derive(Debug, Clone)]
pub struct GroupSpec {
    /// The record's ID in the plugin, `0x800..=0xFFF` (a light plugin's range). It is kept for as long as the group is: a save that holds
    /// the item refers to it.
    pub object_id: u32,
    pub editor_id: String,
    pub name: String,
    /// The armours it combines, by the plugin that first defines each. The first one is the base the record is copied from.
    pub pieces: Vec<FormKey>,
    /// `None`: the sum of the pieces'.
    pub value: Option<u32>,
    pub weight: Option<f32>,
    /// As the game shows it (the record stores it times 100).
    pub armour_rating: Option<f32>,
    /// `None`, or one with no effects: no enchantment.
    pub enchantment: Option<GroupEnchantment>,
    /// `None`, or one with no ingredients: no recipe, so the armour can't be made at the forge.
    pub recipe: Option<GroupRecipe>,
    /// `None`, or one with no ingredients: the armour can't be improved at the armour workbench.
    pub tempering: Option<GroupRecipe>,
    /// The slots the group takes, as the first-person slot mask (bit 0 is slot 30), when they are not the pieces' own. The group's armour
    /// takes exactly these. The change from the pieces' slots is given to every addon: the slots taken away are taken from the addons that
    /// had them, and the slots added go to those (or to every addon when none lost one). An addon whose slots change is copied into the
    /// plugin as a record of its own, with the same model and textures; one left with no slot is an error, since it could not be worn.
    pub slots: Option<u32>,
}

/// The plugin of groups.
#[derive(Debug, Clone, Default)]
pub struct GroupPlugin {
    /// The plugin file; empty when there were no groups.
    pub bytes: Vec<u8>,
    /// Its masters, in load order. It must load after all of them.
    pub masters: Vec<String>,
}

/// Subrecords of an armour copied as they are, the ones that are one FormID, and the ones that list texture swaps with FormIDs in them.
const PLAIN: [&[u8; 4]; 9] = [b"OBND", b"MOD2", b"MO2T", b"MOD4", b"MO4T", b"ICON", b"MICO", b"ICO2", b"MIC2"];
const FORMS: [&[u8; 4]; 6] = [b"RNAM", b"YNAM", b"ZNAM", b"ETYP", b"BIDS", b"BAMT"];
const ALTS: [&[u8; 4]; 2] = [b"MO2S", b"MO4S"];

pub(super) fn u32_at(d: &[u8], o: usize) -> Option<u32> {
    d.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
}

/// The last version of a piece in the load order, and the index of the plugin it is from.
fn find<'a>(found: &'a HashMap<(String, u32), (usize, Record)>, k: &FormKey) -> Result<&'a (usize, Record)> {
    found.get(&(k.plugin.to_ascii_lowercase(), k.id)).with_context(|| format!("the armour {}:{:06X} isn't in the load order", k.plugin, k.id))
}

/// A group's enchantment as a record: the name, the settings of an armour's enchantment (constant effect, on the wearer, no charge) and
/// its effects.
fn enchantment_record(e: &GroupEnchantment, index_of: &dyn Fn(&str) -> Option<usize>, own_index: usize) -> Result<Vec<u8>> {
    let mut body: Vec<u8> = Vec::new();
    let mut push = |kind: &[u8], data: &[u8]| {
        body.extend_from_slice(kind);
        body.extend_from_slice(&(data.len() as u16).to_le_bytes());
        body.extend_from_slice(data);
    };
    let zstr = |s: &str| {
        let mut v = s.as_bytes().to_vec();
        v.push(0);
        v
    };
    push(b"EDID", &zstr(&e.editor_id));
    push(b"OBND", &[0u8; 12]);
    if !e.name.is_empty() {
        push(b"FULL", &zstr(&e.name));
    }
    // Cost, flags, cast type (constant effect), amount, target (self), type (enchantment), charge time, base enchantment, worn restrictions.
    let mut enit = Vec::with_capacity(36);
    for v in [0u32, 0, 0, 0, 0, 6] {
        enit.extend_from_slice(&v.to_le_bytes());
    }
    enit.extend_from_slice(&0f32.to_le_bytes());
    enit.extend_from_slice(&[0u8; 8]);
    push(b"ENIT", &enit);
    for fx in &e.effects {
        anyhow::ensure!(fx.magnitude.is_finite() && fx.magnitude >= 0.0, "an effect has the magnitude {}", fx.magnitude);
        let n = index_of(&fx.effect.plugin).with_context(|| format!("{} isn't among the plugin's masters", fx.effect.plugin))?;
        push(b"EFID", &(((n as u32) << 24) | fx.effect.id).to_le_bytes());
        push(b"EFIT", &[fx.magnitude.to_le_bytes(), fx.area.to_le_bytes(), fx.duration.to_le_bytes()].concat());
    }
    let mut out = b"ENCH".to_vec();
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(((own_index as u32) << 24) | e.object_id).to_le_bytes());
    out.extend_from_slice(&[0u8; 4]); // version control
    out.extend_from_slice(&crate::hair::FORM_VERSION.to_le_bytes());
    out.extend_from_slice(&[0u8; 2]);
    out.extend_from_slice(&body);
    Ok(out)
}

/// A group's recipe as a record: the components, the armour it makes (the group's own record) and where. `tempering`: at the armour
/// workbench, for improving the armour, with the conditions that tempering an enchanted item needs the Arcane Blacksmith perk; otherwise at
/// the forge, with none.
fn recipe_record(r: &GroupRecipe, armour_id: u32, tempering: bool, index_of: &dyn Fn(&str) -> Option<usize>, own_index: usize) -> Result<Vec<u8>> {
    let mut body: Vec<u8> = Vec::new();
    let mut push = |kind: &[u8], data: &[u8]| {
        body.extend_from_slice(kind);
        body.extend_from_slice(&(data.len() as u16).to_le_bytes());
        body.extend_from_slice(data);
    };
    let mut name = r.editor_id.as_bytes().to_vec();
    name.push(0);
    push(b"EDID", &name);
    push(b"COCT", &(r.ingredients.len() as u32).to_le_bytes());
    for i in &r.ingredients {
        let n = index_of(&i.item.plugin).with_context(|| format!("{} isn't among the plugin's masters", i.item.plugin))?;
        push(b"CNTO", &[(((n as u32) << 24) | i.item.id).to_le_bytes(), i.count.to_le_bytes()].concat());
    }
    let skyrim = index_of(FORGE_PLUGIN).with_context(|| format!("{FORGE_PLUGIN} isn't among the plugin's masters"))? as u32;
    if tempering {
        // The conditions of every armour's tempering recipe: the item is not enchanted (function 659, "!= 1", or-ed with the next), or the
        // player has the Arcane Blacksmith perk (HasPerk, function 448, Skyrim.esm 05218E). 32 bytes: the type, the value 1.0, the function,
        // the parameters, who it is about and the third parameter.
        let condition = |kind: u8, function: u16, param: u32| -> Vec<u8> {
            let mut c = vec![kind, 0, 0, 0];
            c.extend_from_slice(&1f32.to_le_bytes());
            c.extend_from_slice(&function.to_le_bytes());
            c.extend_from_slice(&[0, 0]);
            c.extend_from_slice(&param.to_le_bytes());
            c.extend_from_slice(&[0u8; 12]);
            c.extend_from_slice(&u32::MAX.to_le_bytes());
            c
        };
        push(b"CTDA", &condition(0x21, 659, 0));
        push(b"CTDA", &condition(0x00, 448, (skyrim << 24) | 0x05218E));
    }
    push(b"CNAM", &(((own_index as u32) << 24) | armour_id).to_le_bytes());
    let bench = if tempering { ARMOUR_TABLE_KEYWORD } else { FORGE_KEYWORD };
    push(b"BNAM", &((skyrim << 24) | bench).to_le_bytes());
    push(b"NAM1", &1u16.to_le_bytes());
    let mut out = b"COBJ".to_vec();
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(((own_index as u32) << 24) | r.object_id).to_le_bytes());
    out.extend_from_slice(&[0u8; 4]); // version control
    out.extend_from_slice(&crate::hair::FORM_VERSION.to_le_bytes());
    out.extend_from_slice(&[0u8; 2]);
    out.extend_from_slice(&body);
    Ok(out)
}

impl ArmourCatalog {
    /// The plugin of these groups. Nothing is written to disk; the bytes are for the caller to put where the plugin goes. Errors, with
    /// nothing returned, if a group's ID is out of range or used twice, a piece isn't in the load order, or the base piece has something
    /// this does not know how to copy (a script, a template).
    pub fn group_plugin(&self, groups: &[GroupSpec], description: &str) -> Result<GroupPlugin> {
        let mut used = std::collections::HashSet::new();
        for g in groups {
            anyhow::ensure!((0x800..=0xFFF).contains(&g.object_id), "{}: the ID {:X} is outside a light plugin's range 800..FFF", g.editor_id, g.object_id);
            anyhow::ensure!(used.insert(g.object_id), "{}: the ID {:X} is used by another group", g.editor_id, g.object_id);
            if let Some(e) = g.enchantment.as_ref().filter(|e| !e.effects.is_empty()) {
                anyhow::ensure!((0x800..=0xFFF).contains(&e.object_id), "{}: the enchantment's ID {:X} is outside a light plugin's range 800..FFF", g.editor_id, e.object_id);
                anyhow::ensure!(used.insert(e.object_id), "{}: the enchantment's ID {:X} is used by another record", g.editor_id, e.object_id);
                anyhow::ensure!(!e.editor_id.is_empty() && !e.editor_id.contains('\0') && !e.name.contains('\0'), "{}: bad enchantment name", g.editor_id);
            }
            for r in [g.recipe.as_ref(), g.tempering.as_ref()].into_iter().flatten().filter(|r| !r.ingredients.is_empty()) {
                anyhow::ensure!((0x800..=0xFFF).contains(&r.object_id), "{}: the recipe's ID {:X} is outside a light plugin's range 800..FFF", g.editor_id, r.object_id);
                anyhow::ensure!(used.insert(r.object_id), "{}: the recipe's ID {:X} is used by another record", g.editor_id, r.object_id);
                anyhow::ensure!(!r.editor_id.is_empty() && !r.editor_id.contains('\0'), "{}: bad recipe name", g.editor_id);
                anyhow::ensure!(r.ingredients.iter().all(|i| (1..=9999).contains(&i.count)), "{}: an ingredient's count is not between 1 and 9999", g.editor_id);
            }
            anyhow::ensure!(!g.pieces.is_empty(), "{}: a group needs a piece", g.editor_id);
            anyhow::ensure!(g.slots != Some(0), "{}: a group with no slot can't be worn", g.editor_id);
            anyhow::ensure!(!g.editor_id.is_empty() && !g.editor_id.contains('\0') && !g.name.contains('\0'), "{}: bad name", g.editor_id);
        }
        if groups.is_empty() {
            return Ok(GroupPlugin::default());
        }
        // The last version of each wanted armour in the load order, with the plugin it is from.
        let wanted: Vec<&FormKey> = groups.iter().flat_map(|g| &g.pieces).collect();
        let mut found: HashMap<(String, u32), (usize, Record)> = HashMap::new();
        for (index, plugin) in self.plugins.iter().enumerate() {
            if !plugin.has_group(b"ARMO") {
                continue;
            }
            for r in plugin.records(b"ARMO")?.records {
                let (owner, id) = plugin.resolve(r.form_id);
                if wanted.iter().any(|k| k.id == id && k.plugin.eq_ignore_ascii_case(&owner)) {
                    found.insert((owner.to_ascii_lowercase(), id), (index, r));
                }
            }
        }
        // Masters: every plugin a piece was read from and the ones it lists, in load order.
        let position = |name: &str| self.plugins.iter().position(|p| p.name.eq_ignore_ascii_case(name)).unwrap_or(usize::MAX);
        let mut needed: std::collections::BTreeSet<(usize, String)> = std::collections::BTreeSet::new();
        for k in &wanted {
            let (index, _) = find(&found, k)?;
            let plugin = &self.plugins[*index];
            for m in plugin.masters.iter().chain(std::iter::once(&plugin.name)) {
                needed.insert((position(m), m.clone()));
            }
        }
        // An addon copied for its slots brings the plugins it was read from and the ones it lists.
        for g in groups.iter().filter(|g| g.slots.is_some()) {
            for key in &g.pieces {
                let (index, record) = find(&found, key)?;
                let plugin = &self.plugins[*index];
                for form in record.subrecords().filter(|s| s.is(b"MODL")).filter_map(|s| s.u32()) {
                    let (owner, id) = plugin.resolve(form);
                    if let Some(arma) = self.arma_records.get(&FormKey { plugin: owner, id }) {
                        for m in arma.masters.iter().chain(std::iter::once(&arma.plugin)) {
                            needed.insert((position(m), m.clone()));
                        }
                    }
                }
            }
        }
        for e in groups.iter().filter_map(|g| g.enchantment.as_ref()).flat_map(|e| &e.effects) {
            let name = self.plugins.iter().find(|p| p.name.eq_ignore_ascii_case(&e.effect.plugin)).map(|p| p.name.clone());
            let name = name.with_context(|| format!("the magic effect {}:{:06X} isn't in the load order", e.effect.plugin, e.effect.id))?;
            needed.insert((position(&name), name));
        }
        let recipes: Vec<&GroupRecipe> = groups.iter().flat_map(|g| [g.recipe.as_ref(), g.tempering.as_ref()]).flatten().filter(|r| !r.ingredients.is_empty()).collect();
        if !recipes.is_empty() {
            let mut plugins: Vec<&str> = recipes.iter().flat_map(|r| r.ingredients.iter().map(|i| i.item.plugin.as_str())).collect();
            plugins.push(FORGE_PLUGIN);
            for wanted in plugins {
                let name = self.plugins.iter().find(|p| p.name.eq_ignore_ascii_case(wanted)).map(|p| p.name.clone());
                let name = name.with_context(|| format!("{wanted} isn't in the load order"))?;
                needed.insert((position(&name), name));
            }
        }
        let masters: Vec<String> = needed.into_iter().map(|(_, m)| m).collect();
        anyhow::ensure!(masters.len() < 0xFE, "the plugin would need {} masters", masters.len());
        let index_of = |name: &str| masters.iter().position(|m| m.eq_ignore_ascii_case(name));
        let remap = |plugin: &PluginFile, form: u32| -> Result<u32> {
            let (owner, id) = plugin.resolve(form);
            let n = index_of(&owner).with_context(|| format!("{owner} isn't among the plugin's masters"))?;
            Ok(((n as u32) << 24) | id)
        };

        let mut records = Vec::new();
        let mut enchantments = Vec::new();
        let mut cobjs = Vec::new();
        // IDs for the copies of addons: the ones the groups' own records do not use.
        let mut free_ids = (0x800u32..=0xFFF).filter(|id| !used.contains(id));
        let mut copies: Vec<(u32, Vec<u8>)> = Vec::new();
        for g in groups {
            records.push(self.group_record(g, &found, &remap, &|name: &str| index_of(name), masters.len(), &mut free_ids, &mut copies).with_context(|| format!("the group {}", g.editor_id))?);
            if let Some(e) = g.enchantment.as_ref().filter(|e| !e.effects.is_empty()) {
                enchantments.push(enchantment_record(e, &|name: &str| index_of(name), masters.len()).with_context(|| format!("the enchantment of {}", g.editor_id))?);
            }
        }
        for g in groups {
            if let Some(r) = g.recipe.as_ref().filter(|r| !r.ingredients.is_empty()) {
                cobjs.push(recipe_record(r, g.object_id, false, &|name: &str| index_of(name), masters.len()).with_context(|| format!("the recipe of {}", g.editor_id))?);
            }
            if let Some(r) = g.tempering.as_ref().filter(|r| !r.ingredients.is_empty()) {
                cobjs.push(recipe_record(r, g.object_id, true, &|name: &str| index_of(name), masters.len()).with_context(|| format!("the tempering recipe of {}", g.editor_id))?);
            }
        }
        let ids = groups.iter().flat_map(|g| {
            std::iter::once(g.object_id)
                .chain(g.enchantment.as_ref().filter(|e| !e.effects.is_empty()).map(|e| e.object_id))
                .chain([g.recipe.as_ref(), g.tempering.as_ref()].into_iter().flatten().filter(|r| !r.ingredients.is_empty()).map(|r| r.object_id))
        });
        let next = ids.chain(copies.iter().map(|(id, _)| *id)).max().unwrap_or(0x7FF) + 1;
        let addon_records: Vec<Vec<u8>> = copies.into_iter().map(|(_, record)| record).collect();
        let bytes = crate::hair::build_plugin_groups(&masters, description, &[(b"ENCH", &enchantments), (b"ARMA", &addon_records), (b"ARMO", &records), (b"COBJ", &cobjs)], next);
        Ok(GroupPlugin { bytes, masters })
    }

    fn group_record(
        &self,
        g: &GroupSpec,
        found: &HashMap<(String, u32), (usize, Record)>,
        remap: &dyn Fn(&PluginFile, u32) -> Result<u32>,
        index_of: &dyn Fn(&str) -> Option<usize>,
        own_index: usize,
        free_ids: &mut dyn Iterator<Item = u32>,
        copies: &mut Vec<(u32, Vec<u8>)>,
    ) -> Result<Vec<u8>> {
        // What the pieces add up to: addons (as the plugin and the FormID they are read from), slots, keywords and stats.
        let (mut raw_addons, mut keywords): (Vec<(usize, u32)>, Vec<u32>) = (Vec::new(), Vec::new());
        let (mut slots, mut value, mut weight, mut rating) = (0u32, 0u32, 0f32, 0u32);
        for k in &g.pieces {
            let (index, record) = find(found, k)?;
            let plugin = &self.plugins[*index];
            for s in record.subrecords() {
                match &s.kind {
                    b"MODL" => raw_addons.push((*index, s.u32().context("an addon reference shorter than a FormID")?)),
                    b"BOD2" => slots |= u32_at(s.data, 0).context("a body template with no slots")?,
                    b"BODT" => anyhow::bail!("{}:{:06X} has the old body template (BODT), which this does not read", k.plugin, k.id),
                    b"KWDA" => {
                        for i in 0..s.data.len() / 4 {
                            let form = remap(plugin, u32_at(s.data, i * 4).unwrap())?;
                            if !keywords.contains(&form) {
                                keywords.push(form);
                            }
                        }
                    }
                    b"DATA" => {
                        value += u32_at(s.data, 0).unwrap_or(0);
                        weight += u32_at(s.data, 4).map_or(0.0, f32::from_bits);
                    }
                    b"DNAM" => rating += u32_at(s.data, 0).unwrap_or(0),
                    _ => {}
                }
            }
        }
        // The addons the armour lists. With the slots changed, each addon takes the change: the ones that lose a slot get the slots added, and
        // one whose slots change is copied into this plugin with the new ones, so the original (and everything else that wears it) is as it was.
        let mut addons: Vec<u32> = Vec::new();
        let mut list = |form: u32| {
            if !addons.contains(&form) {
                addons.push(form);
            }
        };
        match g.slots {
            None => {
                for (index, raw) in &raw_addons {
                    list(remap(&self.plugins[*index], *raw)?);
                }
            }
            Some(new) => {
                let originals: Vec<(&PluginFile, u32, Option<&ArmaRecord>)> = raw_addons
                    .iter()
                    .map(|(index, raw)| {
                        let plugin = &self.plugins[*index];
                        let (owner, id) = plugin.resolve(*raw);
                        (plugin, *raw, self.arma_records.get(&FormKey { plugin: owner, id }))
                    })
                    .collect();
                // An addon's slots are its own record's; one the load order does not define has the armour's.
                let mask_of = |arma: Option<&ArmaRecord>| arma.and_then(|a| a.record.subrecords().find(|s| s.is(b"BOD2") || s.is(b"BODT")).and_then(|s| u32_at(s.data, 0))).unwrap_or(slots);
                let before = originals.iter().fold(0, |all, (_, _, a)| all | mask_of(*a));
                let (removed, added) = (before & !new, new & !before);
                for (plugin, raw, arma) in &originals {
                    let mask = mask_of(*arma);
                    let now = (mask & !removed) | if removed == 0 || mask & removed != 0 { added } else { 0 };
                    let name = arma.and_then(|a| a.record.editor_id()).unwrap_or_else(|| format!("{raw:08X}"));
                    anyhow::ensure!(now != 0, "the addon {name} would have no slot: give the group a slot for it to take");
                    match arma {
                        Some(arma) if now != mask => {
                            let id = free_ids.next().context("the plugin has no room for the copy of an addon")?;
                            let form_id = ((own_index as u32) << 24) | id;
                            let editor_id = format!("{}Addon{}", g.editor_id, copies.len() + 1);
                            copies.push((id, patched_addon(arma, index_of, &|_: &str| None, Some(&AddonCopy { editor_id: &editor_id, form_id, slots: now }))?));
                            list(form_id);
                        }
                        _ => list(remap(plugin, *raw)?),
                    }
                }
                slots = new;
            }
        }
        let value = g.value.unwrap_or(value);
        let weight = g.weight.unwrap_or(weight);
        let rating = g.armour_rating.map_or(rating, |r| (r * 100.0).round().max(0.0) as u32);

        // The record: the base piece's, in its order, with what is the group's own swapped in.
        let (index, base) = find(found, &g.pieces[0])?;
        let plugin = &self.plugins[*index];
        let zstr = |s: &str| {
            let mut v = s.as_bytes().to_vec();
            v.push(0);
            v
        };
        let mut body: Vec<u8> = Vec::new();
        let mut push = |kind: &[u8], data: &[u8]| -> Result<()> {
            anyhow::ensure!(data.len() <= u16::MAX as usize, "a subrecord is too large to write");
            body.extend_from_slice(kind);
            body.extend_from_slice(&(data.len() as u16).to_le_bytes());
            body.extend_from_slice(data);
            Ok(())
        };
        let (mut addons_done, mut data_done, mut rating_done, mut eitm_done) = (false, false, false, false);
        let enchantment = g.enchantment.as_ref().filter(|e| !e.effects.is_empty());
        let base_has_eitm = base.subrecords().any(|s| s.is(b"EITM"));
        for s in base.subrecords() {
            let kind = &s.kind;
            if kind == b"EDID" {
                push(kind, &zstr(&g.editor_id))?;
            } else if kind == b"FULL" {
                push(kind, &zstr(&g.name))?;
                // A base with no enchantment of its own still gets the group's, after its name.
                if let Some(e) = enchantment.filter(|_| !base_has_eitm) {
                    push(b"EITM", &(((own_index as u32) << 24) | e.object_id).to_le_bytes())?;
                    eitm_done = true;
                }
            } else if kind == b"DESC" {
                push(kind, &zstr(""))?;
            } else if kind == b"EITM" {
                // The group's own enchantment, if it has one, in place of the piece's.
                if let Some(e) = enchantment {
                    push(kind, &(((own_index as u32) << 24) | e.object_id).to_le_bytes())?;
                    eitm_done = true;
                }
            } else if kind == b"EAMT" {
                // An armour's charge is not used: dropped with the piece's enchantment.
            } else if kind == b"BOD2" {
                let mut data = s.data.to_vec();
                data.get_mut(..4).context("a body template with no slots")?.copy_from_slice(&slots.to_le_bytes());
                push(kind, &data)?;
            } else if kind == b"KSIZ" {
                push(kind, &(keywords.len() as u32).to_le_bytes())?;
            } else if kind == b"KWDA" {
                push(kind, &keywords.iter().flat_map(|k| k.to_le_bytes()).collect::<Vec<_>>())?;
            } else if kind == b"MODL" {
                if !addons_done {
                    for a in &addons {
                        push(kind, &a.to_le_bytes())?;
                    }
                    addons_done = true;
                }
            } else if kind == b"DATA" {
                push(kind, &[value.to_le_bytes(), weight.to_le_bytes()].concat())?;
                data_done = true;
            } else if kind == b"DNAM" {
                push(kind, &rating.to_le_bytes())?;
                rating_done = true;
            } else if FORMS.iter().any(|k| *k == kind) {
                let form = remap(plugin, s.u32().context("a FormID subrecord shorter than a FormID")?)?;
                push(kind, &form.to_le_bytes())?;
            } else if ALTS.iter().any(|k| *k == kind) {
                // A count, then for each: a length-prefixed shape name, the texture set's FormID and the 3D index.
                let mut data = s.data.to_vec();
                let count = u32_at(&data, 0).context("a texture swap list with no count")?;
                let mut q = 4;
                for _ in 0..count {
                    let len = u32_at(&data, q).context("a texture swap cut short")? as usize;
                    let at = q + 4 + len;
                    let form = u32_at(&data, at).context("a texture swap cut short")?;
                    data.get_mut(at..at + 4).context("a texture swap cut short")?.copy_from_slice(&remap(plugin, form)?.to_le_bytes());
                    q = at + 8;
                }
                push(kind, &data)?;
            } else if PLAIN.iter().any(|k| *k == kind) {
                push(kind, s.data)?;
            } else {
                let what = match kind {
                    b"VMAD" => "a script".to_string(),
                    b"TNAM" => "a template armour".to_string(),
                    _ => format!("a {} subrecord this does not know how to copy", String::from_utf8_lossy(kind)),
                };
                anyhow::bail!("the base armour has {what}");
            }
        }
        // A base without these still gives the group what it needs.
        if let (Some(e), false) = (enchantment, eitm_done) {
            push(b"EITM", &(((own_index as u32) << 24) | e.object_id).to_le_bytes())?;
        }
        if !addons_done {
            for a in &addons {
                push(b"MODL", &a.to_le_bytes())?;
            }
        }
        if !data_done {
            push(b"DATA", &[value.to_le_bytes(), weight.to_le_bytes()].concat())?;
        }
        if !rating_done {
            push(b"DNAM", &rating.to_le_bytes())?;
        }
        let mut out = b"ARMO".to_vec();
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(((own_index as u32) << 24) | g.object_id).to_le_bytes());
        out.extend_from_slice(&[0u8; 4]); // version control
        out.extend_from_slice(&crate::hair::FORM_VERSION.to_le_bytes());
        out.extend_from_slice(&[0u8; 2]);
        out.extend_from_slice(&body);
        Ok(out)
    }
}
