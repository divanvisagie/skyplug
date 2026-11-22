//! Groups: new armours made of several armours' addons (Arcanaeum ADR-0051).
//!
//! An armour (`ARMO`) lists the addons (`ARMA`) it is worn as, and each addon has its own model and slots, so one armour can be worn as
//! the models of several others without any mesh being joined. [`ArmourCatalog::group_plugin`] writes a light plugin of such armours:
//! each is a copy of its first piece's record with a name and editor ID of its own, a new FormID, the addons of every piece, the union
//! of their slots and keywords, and stats that are the pieces' sums unless the group says otherwise. The enchantment is not carried
//! over (the first piece's would be a wrong one): a group has none until it is given one. The plugin has to load after the plugins the
//! pieces come from, which are its masters.

use super::*;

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

fn u32_at(d: &[u8], o: usize) -> Option<u32> {
    d.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
}

/// The last version of a piece in the load order, and the index of the plugin it is from.
fn find<'a>(found: &'a HashMap<(String, u32), (usize, Record)>, k: &FormKey) -> Result<&'a (usize, Record)> {
    found.get(&(k.plugin.to_ascii_lowercase(), k.id)).with_context(|| format!("the armour {}:{:06X} isn't in the load order", k.plugin, k.id))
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
            anyhow::ensure!(!g.pieces.is_empty(), "{}: a group needs a piece", g.editor_id);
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
        let masters: Vec<String> = needed.into_iter().map(|(_, m)| m).collect();
        anyhow::ensure!(masters.len() < 0xFE, "the plugin would need {} masters", masters.len());
        let index_of = |name: &str| masters.iter().position(|m| m.eq_ignore_ascii_case(name));
        let remap = |plugin: &PluginFile, form: u32| -> Result<u32> {
            let (owner, id) = plugin.resolve(form);
            let n = index_of(&owner).with_context(|| format!("{owner} isn't among the plugin's masters"))?;
            Ok(((n as u32) << 24) | id)
        };

        let mut records = Vec::new();
        for g in groups {
            records.push(self.group_record(g, &found, &remap, masters.len()).with_context(|| format!("the group {}", g.editor_id))?);
        }
        let next = groups.iter().map(|g| g.object_id).max().unwrap_or(0x7FF) + 1;
        let bytes = crate::hair::build_plugin_groups(&masters, description, &[(b"ARMO", &records)], next);
        Ok(GroupPlugin { bytes, masters })
    }

    fn group_record(
        &self,
        g: &GroupSpec,
        found: &HashMap<(String, u32), (usize, Record)>,
        remap: &dyn Fn(&PluginFile, u32) -> Result<u32>,
        own_index: usize,
    ) -> Result<Vec<u8>> {
        // What the pieces add up to: addons, slots, keywords and stats.
        let (mut addons, mut keywords): (Vec<u32>, Vec<u32>) = (Vec::new(), Vec::new());
        let (mut slots, mut value, mut weight, mut rating) = (0u32, 0u32, 0f32, 0u32);
        for k in &g.pieces {
            let (index, record) = find(found, k)?;
            let plugin = &self.plugins[*index];
            for s in record.subrecords() {
                match &s.kind {
                    b"MODL" => {
                        let form = remap(plugin, s.u32().context("an addon reference shorter than a FormID")?)?;
                        if !addons.contains(&form) {
                            addons.push(form);
                        }
                    }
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
        let (mut addons_done, mut data_done, mut rating_done) = (false, false, false);
        for s in base.subrecords() {
            let kind = &s.kind;
            if kind == b"EDID" {
                push(kind, &zstr(&g.editor_id))?;
            } else if kind == b"FULL" {
                push(kind, &zstr(&g.name))?;
            } else if kind == b"DESC" {
                push(kind, &zstr(""))?;
            } else if kind == b"EITM" || kind == b"EAMT" {
                // The enchantment is not carried over.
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
