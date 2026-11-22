//! What a group's enchantment and recipe can be given (Arcanaeum ADR-0051): every magic effect that works while an armour is worn, and every
//! miscellaneous item and alchemy ingredient. For a picker to search; the effects and ingredients the pieces already have come first.

use super::*;

/// A magic effect an armour's enchantment can be given.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectChoice {
    pub effect: FormKey,
    pub name: String,
    pub editor_id: String,
    /// It is a constant effect on the wearer (casting type 0, delivery 0), so it does something while the armour is worn. Any other
    /// can be put in an enchantment, but it does nothing, or something the game didn't mean, on armour.
    pub worn: bool,
}

/// What kind of record an ingredient is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    /// Ingots, leather, hides: a miscellaneous item.
    Misc,
    /// An alchemy ingredient (a plant, a part of a creature).
    Ingredient,
}

/// An item a recipe can use.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemChoice {
    pub item: FormKey,
    pub name: String,
    pub kind: ItemKind,
}

impl ArmourCatalog {
    /// Every magic effect with a name, as the load order has each, sorted by name; [`EffectChoice::worn`] tells the ones that work while worn.
    pub fn magic_effects(&self, resolver: Option<&AssetResolver>) -> Vec<EffectChoice> {
        let mut found: HashMap<FormKey, (String, Option<RawText>, String, bool)> = HashMap::new();
        for plugin in &self.plugins {
            if !plugin.has_group(b"MGEF") {
                continue;
            }
            let Ok(list) = plugin.records(b"MGEF") else { continue };
            for r in &list.records {
                let (owner, id) = plugin.resolve(r.form_id);
                let key = FormKey { plugin: owner, id };
                let data = r.subrecords().find(|s| s.is(b"DATA")).map(|s| s.data.to_vec()).unwrap_or_default();
                let at = |o: usize| super::group::u32_at(&data, o);
                let worn = at(80) == Some(0) && at(84) == Some(0);
                let name = r.subrecords().find(|s| s.is(b"FULL")).and_then(|s| if plugin.is_localized() { s.u32().map(RawText::Id) } else { Some(RawText::Text(s.string())) });
                found.insert(key, (plugin.name.clone(), name, r.editor_id().unwrap_or_default(), worn));
            }
        }
        let mut tables = StringTables::new();
        let mut out: Vec<EffectChoice> = found
            .into_iter()
            .filter_map(|(effect, (file, name, editor_id, worn))| {
                let name = name.and_then(|n| self.text(&n, &file, resolver, &mut tables))?;
                Some(EffectChoice { effect, name, editor_id, worn })
            })
            .collect();
        out.sort_by_cached_key(|e| (e.name.to_lowercase(), e.effect.id));
        out
    }

    /// Every enchantment of the game that is a constant effect on the wearer (the kind armour has), with its effects, sorted by name. An
    /// enchantment with no name of its own is named by its editor ID.
    pub fn worn_enchantments(&self, resolver: Option<&AssetResolver>) -> Vec<(FormKey, Enchantment)> {
        let mut worn: HashMap<FormKey, bool> = HashMap::new();
        for plugin in &self.plugins {
            if !plugin.has_group(b"ENCH") {
                continue;
            }
            let Ok(list) = plugin.records(b"ENCH") else { continue };
            for r in &list.records {
                let (owner, id) = plugin.resolve(r.form_id);
                let enit = r.subrecords().find(|s| s.is(b"ENIT")).map(|s| s.data.to_vec()).unwrap_or_default();
                let at = |o: usize| super::group::u32_at(&enit, o);
                worn.insert(FormKey { plugin: owner, id }, at(8) == Some(0) && at(16) == Some(0));
            }
        }
        let mut tables = StringTables::new();
        let mut out: Vec<(FormKey, Enchantment)> = worn
            .into_iter()
            .filter(|(_, ok)| *ok)
            .filter_map(|(key, _)| self.enchantment(&key, resolver, &mut tables).filter(|e| !e.effects.is_empty()).map(|e| (key, e)))
            .collect();
        out.sort_by_cached_key(|(k, e)| (e.name.to_lowercase(), k.id));
        out
    }

    /// The items a recipe can use as an ingredient: miscellaneous items and alchemy ingredients with a name, as the load order has each,
    /// sorted by name.
    pub fn ingredient_choices(&self, resolver: Option<&AssetResolver>) -> Vec<ItemChoice> {
        let mut found: HashMap<FormKey, (String, Option<RawText>, ItemKind)> = HashMap::new();
        for plugin in &self.plugins {
            for (label, kind) in [(b"MISC", ItemKind::Misc), (b"INGR", ItemKind::Ingredient)] {
                if !plugin.has_group(label) {
                    continue;
                }
                let Ok(list) = plugin.records(label) else { continue };
                for r in &list.records {
                    let (owner, id) = plugin.resolve(r.form_id);
                    let name = r.subrecords().find(|s| s.is(b"FULL")).and_then(|s| if plugin.is_localized() { s.u32().map(RawText::Id) } else { Some(RawText::Text(s.string())) });
                    found.insert(FormKey { plugin: owner, id }, (plugin.name.clone(), name, kind));
                }
            }
        }
        let mut tables = StringTables::new();
        let mut out: Vec<ItemChoice> = found
            .into_iter()
            .filter_map(|(item, (file, name, kind))| {
                let name = name.and_then(|n| self.text(&n, &file, resolver, &mut tables))?;
                Some(ItemChoice { item, name, kind })
            })
            .collect();
        out.sort_by_cached_key(|c| (c.name.to_lowercase(), c.item.id));
        out
    }
}
