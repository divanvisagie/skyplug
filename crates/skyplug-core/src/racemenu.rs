//! What RaceMenu adds to the character creation screen's face sliders: more sliders and ready-made shapes, and the files with the shapes
//! they pull a face into. Mods list theirs in `meshes/actors/character/facegenmorphs/<plugin>/`: `races.ini` names the slider lists of each
//! race, `morphs.ini` the files of extra shapes for a head part, by the file of the game's own shapes that part has.
//!
//! The shapes work like the game's own ([`crate::face::shapes`]), so a finished face can have them too.

use std::collections::HashMap;

use crate::armour::BodySex;
use crate::assets::AssetResolver;

const FOLDER: &str = "meshes/actors/character/facegenmorphs";
/// More ready-made shapes than any list has; a number past it is a mistake in the file.
const MAX_PRESETS: u32 = 500;

/// Where RaceMenu puts a slider, by its category's number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Category {
    Body,
    Head,
    Face,
    Eyes,
    Brow,
    Mouth,
    Hair,
    Expression,
    Extra,
}

impl Category {
    fn of(number: i32) -> Self {
        match number {
            4 => Category::Body,
            8 => Category::Head,
            16 => Category::Face,
            32 => Category::Eyes,
            64 => Category::Brow,
            128 => Category::Mouth,
            256 => Category::Hair,
            1024 => Category::Expression,
            _ => Category::Extra,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// The shape at -1 and the one at 1; `None` where it only goes one way.
    Slider { low: Option<String>, high: Option<String> },
    /// Ready-made shapes: the family's name with a number from 1 to `count`; 0 is none.
    Preset { family: String, count: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slider {
    /// The name in the list, which RaceMenu's saved characters have too.
    pub name: String,
    /// What RaceMenu's window calls it, or the name again.
    pub label: String,
    pub category: Category,
    pub kind: Kind,
}

impl Slider {
    /// The least and the most it can be set to.
    pub fn range(&self) -> (f32, f32) {
        match &self.kind {
            Kind::Slider { low, high } => (if low.is_some() { -1.0 } else { 0.0 }, if high.is_some() { 1.0 } else { 0.0 }),
            Kind::Preset { count, .. } => (0.0, *count as f32),
        }
    }

    /// The shape it pulls the face into at `value`, and how strongly.
    fn shape(&self, value: f32) -> Option<(String, f32)> {
        match &self.kind {
            _ if value == 0.0 => None,
            Kind::Slider { low, high } => (if value > 0.0 { high } else { low }).clone().map(|name| (name, value.abs())),
            Kind::Preset { family, count } => Some(value.round() as u32).filter(|n| (1..=*count).contains(n)).map(|n| (format!("{family}{n}"), 1.0)),
        }
    }
}

/// The sliders the load order's mods add.
#[derive(Debug, Clone, Default)]
pub struct Sliders {
    /// By race (lower case) and sex, in the order listed.
    races: HashMap<(String, bool), Vec<Slider>>,
    /// The files of extra shapes, by the file of the game's shapes ([`path`]).
    files: HashMap<String, Vec<String>>,
}

impl Sliders {
    /// Read what the plugins of `load_order` add.
    pub fn read(resolver: &AssetResolver, load_order: &[String]) -> Self {
        let text = |path: &str| resolver.read_asset(path).ok().flatten().map(|b| String::from_utf8_lossy(&b).into_owned());
        let mut out = Sliders::default();
        let mut lists: HashMap<String, Option<[Vec<Slider>; 2]>> = HashMap::new();
        for plugin in load_order {
            let folder = format!("{FOLDER}/{}", plugin.to_lowercase());
            let mut labels = None;
            for (_, list) in text(&format!("{folder}/morphs.ini")).iter().flat_map(|t| entries(t)).filter(|(k, _)| k.eq_ignore_ascii_case("extension")) {
                let mut names = list.split(',').map(str::trim).filter(|n| !n.is_empty());
                let Some(of) = names.next() else { continue };
                let files = out.files.entry(path(of)).or_default();
                for file in names.map(|n| path(&format!("{FOLDER}/morphs/{n}"))) {
                    if !files.contains(&file) {
                        files.push(file);
                    }
                }
            }
            for (race, list) in text(&format!("{folder}/races.ini")).iter().flat_map(|t| entries(t)) {
                for file in list.split(',').map(|f| format!("{folder}/{}", f.trim().replace('\\', "/").to_lowercase())) {
                    let read = || {
                        let labels = labels.get_or_insert_with(|| labels_of(resolver, plugin));
                        let mut both = slider_list(&text(&file)?);
                        for s in both.iter_mut().flatten() {
                            s.label = labels.get(&s.name.to_lowercase()).unwrap_or(&s.name).clone();
                        }
                        Some(both)
                    };
                    let Some(both) = lists.entry(file.clone()).or_insert_with(read) else { continue };
                    for (female, sliders) in both.iter().enumerate() {
                        let of = out.races.entry((race.to_lowercase(), female == 1)).or_default();
                        // RaceMenu lists a few in two categories; it is still one slider.
                        for s in sliders {
                            if !of.iter().any(|o| o.name == s.name) {
                                of.push(s.clone());
                            }
                        }
                    }
                }
            }
        }
        out
    }

    /// The sliders of an install's enabled plugins.
    pub fn for_game(resolver: &AssetResolver, paths: &crate::GamePaths) -> anyhow::Result<Self> {
        let mut enabled: Vec<_> = paths.plugin_status()?.into_iter().filter(|p| p.state == crate::plugins::State::Enabled).collect();
        enabled.sort_by_key(|p| p.load_order);
        Ok(Self::read(resolver, &enabled.into_iter().map(|p| p.name).collect::<Vec<_>>()))
    }

    pub fn of(&self, race: &str, sex: BodySex) -> &[Slider] {
        self.races.get(&(race.to_lowercase(), sex == BodySex::Female)).map_or(&[], Vec::as_slice)
    }

    /// The files of extra shapes for a head part whose own shapes are in `sliders` ([`crate::hair::ShapeFiles`]).
    pub fn files(&self, sliders: &str) -> &[String] {
        self.files.get(&path(sliders)).map_or(&[], Vec::as_slice)
    }
}

/// What a plugin's sliders are called in its window, by name (lower case): the English names in its translation file, `$name<tab>text`
/// on each line in UTF-16.
fn labels_of(resolver: &AssetResolver, plugin: &str) -> HashMap<String, String> {
    let stem = plugin.rsplit_once('.').map_or(plugin, |(stem, _)| stem).to_lowercase();
    let bytes = resolver.read_asset(&format!("interface/translations/{stem}_english.txt")).ok().flatten().unwrap_or_default();
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    let text = String::from_utf16_lossy(&units);
    text.lines().filter_map(|l| l.trim_start_matches('\u{feff}').strip_prefix('$')?.split_once('\t')).map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_string())).filter(|(_, v)| !v.is_empty()).collect()
}

/// The shapes that `values` (by slider name) pull a face into, with how strongly.
pub fn shapes<'a>(sliders: &[Slider], values: impl IntoIterator<Item = (&'a String, &'a f32)>) -> Vec<(String, f32)> {
    values.into_iter().filter_map(|(name, value)| sliders.iter().find(|s| s.name == *name)?.shape(*value)).collect()
}

/// A path as the lists are searched by: lower case, forward slashes, from `meshes/`.
fn path(p: &str) -> String {
    let p = p.replace('\\', "/").to_lowercase();
    if p.starts_with("meshes/") { p } else { format!("meshes/{p}") }
}

/// The `name = value` lines; `#` and `;` start a comment. A section's heading comes as itself with no value.
fn entries(text: &str) -> Vec<(&str, &str)> {
    text.lines()
        .map(|l| l.split(['#', ';']).next().unwrap_or_default().trim())
        .filter_map(|l| l.split_once('=').map(|(k, v)| (k.trim(), v.trim())).or(l.starts_with('[').then_some((l, ""))))
        .collect()
}

/// A list's sliders for men and for women. Lines this can't use (the head parts, which are chosen by name) are left out.
fn slider_list(text: &str) -> [Vec<Slider>; 2] {
    let mut out = [Vec::new(), Vec::new()];
    let mut female = false;
    for (name, value) in entries(text) {
        if name.starts_with('[') {
            female = name.eq_ignore_ascii_case("[female]");
            continue;
        }
        let fields: Vec<&str> = value.split(',').map(str::trim).collect();
        let [category, kind, a, rest @ ..] = &fields[..] else { continue };
        let shape = |n: &str| (!n.is_empty() && !n.eq_ignore_ascii_case("none")).then(|| n.to_string());
        let kind = match (kind.to_lowercase().as_str(), rest) {
            ("slider", [b, ..]) => Kind::Slider { low: shape(a), high: shape(b) },
            ("preset", [count, ..]) => match count.parse() {
                Ok(count) if count <= MAX_PRESETS => Kind::Preset { family: a.to_string(), count },
                _ => continue,
            },
            _ => continue,
        };
        let Ok(category) = category.parse() else { continue };
        out[usize::from(female)].push(Slider { name: name.to_string(), label: name.to_string(), category: Category::of(category), kind });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bsa::tests::temp_dir;

    #[test]
    fn the_lists_give_each_race_and_sex_its_sliders_and_a_head_part_its_extra_files() {
        let data = temp_dir("racemenu_sliders");
        let folder = data.join("meshes/actors/character/facegenmorphs/some.esp");
        std::fs::create_dir_all(folder.join("sliders")).unwrap();
        std::fs::write(folder.join("races.ini"), "# races\nBretonRace = sliders\\Human.ini\nKhajiitRace = sliders\\none.ini\n").unwrap();
        std::fs::write(folder.join("morphs.ini"), "extension = Actors\\Head.tri, a\\One.tri, two.tri\nextension = actors\\head.tri, two.tri\n").unwrap();
        let list = "[Male]\nBeard = 16, Slider, In, Out\n[Female]\nEyes = 32, Preset, EyeType, 3 # three\nChin = 128, Slider, None, ChinOut\nEyes = 8, Slider, X, Y\nFacePart = 8, HeadPart, 1\nBad = 8, Preset, B, many\n";
        std::fs::write(folder.join("sliders/human.ini"), list).unwrap();
        std::fs::create_dir_all(data.join("interface/translations")).unwrap();
        let names: Vec<u8> = "\u{feff}$Chin\tChin Depth\r\n$Other\tX\r\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        std::fs::write(data.join("interface/translations/some_english.txt"), names).unwrap();
        let sliders = Sliders::read(&AssetResolver::new(&data, vec![]), &["Skyrim.esm".into(), "Some.esp".into()]);
        let women = sliders.of("bretonrace", BodySex::Female);
        assert_eq!(women.iter().map(|s| (s.name.as_str(), s.category, s.range())).collect::<Vec<_>>(), [("Eyes", Category::Eyes, (0.0, 3.0)), ("Chin", Category::Mouth, (0.0, 1.0))]);
        assert_eq!(women.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(), ["Eyes", "Chin Depth"]);
        assert_eq!(sliders.of("BretonRace", BodySex::Male).len(), 1);
        assert!(sliders.of("KhajiitRace", BodySex::Male).is_empty() && sliders.of("NordRace", BodySex::Male).is_empty());
        let files = ["meshes/actors/character/facegenmorphs/morphs/a/one.tri", "meshes/actors/character/facegenmorphs/morphs/two.tri"];
        assert_eq!(sliders.files("meshes/Actors/HEAD.tri"), files);
        assert!(sliders.files("other.tri").is_empty());

        let set = |values: &[(&str, f32)]| shapes(women, &values.iter().map(|(n, v)| (n.to_string(), *v)).collect::<std::collections::BTreeMap<_, _>>());
        assert_eq!(set(&[("Eyes", 2.0), ("Chin", 0.5), ("Gone", 1.0)]), [("ChinOut".to_string(), 0.5), ("EyeType2".to_string(), 1.0)]);
        assert_eq!(set(&[("Eyes", 4.0), ("Chin", -0.5)]), [], "past the last, and the way it doesn't go");
        std::fs::remove_dir_all(&data).unwrap();
    }
}
