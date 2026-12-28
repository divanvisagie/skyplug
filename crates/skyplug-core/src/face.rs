//! The player's own looks, read from a save: head parts, skin tone, hair colour and the face's sliders.
//!
//! They are in the change form of the player's base record (`NPC_` `0x7`), in the block a save writes when the
//! character was made or changed in the character creation screen. The fields before the block aren't decoded, so
//! it is found by its shape (two counts that are always 19 and 4, at places its own lengths give), next to the
//! end of the form. The head parts are `HDPT` records ([`crate::hair::HairCatalog`]), the hair colour a `CLFM`,
//! the skin texture a `TXST`.

use std::path::Path;

use anyhow::{Context, Result};

use crate::armour::FormKey;
use crate::outfit::{Names, find_change_form, ref_id, skip, vsval};
use crate::saves::open;

/// The player's base record.
const PLAYER_BASE: u32 = 0x7;
/// Change form type 9 is an `NPC_`.
const NPC: u8 = 9;
/// The change flag that says the form has a face block.
const CHANGE_FACE: u32 = 0x800;
const SLIDERS: usize = 19;
const PRESETS: usize = 4;
/// What each slider pulls the face to: the shape for a positive value and the one for a negative. The last slider (a vampire's
/// face) goes by the race instead. Measured on the game's own finished faces, which have their sliders baked in.
pub const SLIDER_SHAPES: [(&str, &str); 18] = [
    ("NoseLong", "NoseShort"),
    ("NoseUp", "NoseDown"),
    ("JawDown", "JawUp"),
    ("JawWide", "JawNarrow"),
    ("JawForward", "JawBack"),
    ("CheeksUp", "CheeksDown"),
    ("CheeksOut", "CheeksIn"),
    ("EyesMoveUp", "EyesMoveDown"),
    ("EyesMoveOut", "EyesMoveIn"),
    ("BrowUp", "BrowDown"),
    ("BrowOut", "BrowIn"),
    ("BrowForward", "BrowBack"),
    ("LipMoveUp", "LipMoveDown"),
    ("LipMoveOut", "LipMoveIn"),
    ("ChinWide", "ChinThin"),
    ("ChinMoveDown", "ChinMoveUp"),
    ("Underbite", "Overbite"),
    ("EyesForward", "EyesBack"),
];
/// The families of preset shapes and which preset picks from each; the second preset isn't used.
pub const PRESET_SHAPES: [(usize, &str); 3] = [(0, "NoseType"), (2, "EyesType"), (3, "LipType")];
/// A slider that isn't set holds the largest number there is.
pub const UNSET: f32 = 1000.0;
/// The shape a light body's head takes, by how light it is, so its neck meets the body's.
pub const THIN_SHAPE: &str = "SkinnyMorph";
const MAX_PARTS: usize = 64;
/// How many bytes may follow the block: the sex, and what a mod may have changed after it (outfits).
const MAX_AFTER: usize = 16;

/// How a character looks, as the save has it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Face {
    /// The editor ID of the race, like `BretonRace`.
    pub race: String,
    /// The hair colour, a `CLFM` record.
    pub hair_colour: Option<FormKey>,
    /// Red, green and blue of the skin.
    pub skin_tone: [u8; 3],
    /// The complexion: a texture set for the face.
    pub skin_texture: Option<FormKey>,
    /// The head parts: face, eyes, hair, brows, mouth and so on, without the extra parts those bring along.
    pub parts: Vec<FormKey>,
    /// The sliders, as an `NPC_` record's `NAM9` has them.
    pub sliders: Vec<f32>,
    /// The nose, brow, eye and mouth presets, as `NAMA` has them; -1 is none.
    pub presets: Vec<i32>,
}

/// The name of a race's shape in a head part's race file. A vampire's race has none: it looks like the race it was.
pub fn race_shape(race: &str) -> &str {
    race.strip_suffix("Vampire").unwrap_or(race)
}

/// The shapes that sliders and presets (an `NPC_` record's `NAM9` and `NAMA`, or a [`Face`]'s) pull a face of this race into, with
/// how strongly, for a head part's slider file. A vampire's face has a shape of its own on top.
pub fn shapes(race: &str, sliders: &[f32], presets: &[i32]) -> Vec<(String, f32)> {
    let set = sliders.iter().zip(SLIDER_SHAPES).filter(|(v, _)| **v != 0.0 && v.abs() < UNSET);
    let mut out: Vec<(String, f32)> = set.map(|(v, (up, down))| (if *v > 0.0 { up } else { down }.to_string(), v.abs())).collect();
    out.extend(PRESET_SHAPES.iter().filter_map(|(i, family)| presets.get(*i).filter(|n| **n > 0).map(|n| (format!("{family}{n}"), 1.0))));
    if race.ends_with("Vampire") {
        out.push(("VampireMorph".into(), 1.0));
    }
    out
}

/// Read a save file and say how the player looks; `None` if the save doesn't say (the character was never made).
pub fn read_face_from_file(path: &Path) -> Result<Option<Face>> {
    let buf = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    face(&buf).with_context(|| path.display().to_string())
}

/// How the player looks in a save held in memory.
pub fn face(buf: &[u8]) -> Result<Option<Face>> {
    let (forms, found) = find_change_form(buf, NPC, PLAYER_BASE)?;
    let Some((_, data)) = found.filter(|(flags, _)| flags & CHANGE_FACE != 0) else { return Ok(None) };
    let race = open(buf)?.header.player_race_editor_id;
    find_block(&data, &forms.names()).map(|face| Some(Face { race, ..face })).context("couldn't find the player's face in the save")
}

/// The block nearest the end that parses and leaves next to nothing after it.
fn find_block(b: &[u8], names: &Names) -> Option<Face> {
    (0..b.len()).rev().find_map(|start| block(b, start, names).filter(|(_, end)| b.len() - end <= MAX_AFTER).map(|(face, _)| face))
}

fn block(b: &[u8], start: usize, names: &Names) -> Option<(Face, usize)> {
    // The record a RefID names. Nothing (0) is none, and a kind that isn't known means this is no block.
    let key = |p: usize| -> Option<Option<FormKey>> {
        let form = names.form_id(ref_id(b.get(p..p + 3)?))?;
        Some(if form == 0 { None } else { names.key(form) })
    };
    if *b.get(start)? != 1 {
        return None;
    }
    let hair_colour = key(start + 1)?;
    let tone = b.get(start + 4..start + 8)?;
    let skin_texture = key(start + 8)?;
    let (count, mut p) = vsval(b, start + 11)?;
    if count > MAX_PARTS {
        return None;
    }
    let mut parts = Vec::with_capacity(count);
    for _ in 0..count {
        parts.extend(key(p)?);
        p = skip(b, p, 3)?;
    }
    if *b.get(p)? != 1 {
        return None;
    }
    let numbers = |p: usize, count: usize| -> Option<(Vec<[u8; 4]>, usize)> {
        if u32::from_le_bytes(b.get(p..p + 4)?.try_into().ok()?) as usize != count {
            return None;
        }
        let end = p + 4 + count * 4;
        Some((b.get(p + 4..end)?.chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]]).collect(), end))
    };
    let (sliders, p) = numbers(p + 1, SLIDERS)?;
    let (presets, end) = numbers(p, PRESETS)?;
    let face = Face {
        race: String::new(),
        hair_colour,
        skin_tone: [tone[0], tone[1], tone[2]],
        skin_texture,
        parts,
        sliders: sliders.into_iter().map(f32::from_le_bytes).collect(),
        presets: presets.into_iter().map(i32::from_le_bytes).collect(),
    };
    Some((face, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The face block of a real save (a Breton woman), with the bytes round it: 3 of the race before, the sex after.
    fn real() -> Vec<u8> {
        let mut b = vec![0x41, 0x37, 0x46];
        b.extend([1, 0x4f, 0x75, 0x65, 0x9b, 0x8b, 0x84, 0, 0x45, 0x16, 0x47, 0x18]);
        b.extend([0x45, 0x16, 0x21, 0x45, 0x15, 0x0f, 0x4e, 0xc1, 0xb2, 0x45, 0x10, 0xb2, 0x44, 0x02, 0x25, 0x4e, 0x4d, 0xa1]);
        b.push(1);
        b.extend(19u32.to_le_bytes());
        for i in 0..19 {
            b.extend((i as f32 / 10.0).to_le_bytes());
        }
        b.extend(4u32.to_le_bytes());
        for n in [16i32, -1, 16, 12] {
            b.extend(n.to_le_bytes());
        }
        b.push(1);
        b
    }

    fn read(b: &[u8]) -> Option<Face> {
        let plugins = vec!["Skyrim.esm".to_string()];
        find_block(b, &Names { plugins: &plugins, lights: &[], ids: &[] })
    }

    #[test]
    fn a_face_block_gives_the_parts_the_colours_and_the_sliders() {
        let face = read(&real()).expect("a face");
        let key = |id| FormKey { plugin: "skyrim.esm".into(), id };
        assert_eq!(face.hair_colour, Some(key(0x0F_7565)));
        assert_eq!(face.skin_tone, [0x9b, 0x8b, 0x84]);
        assert_eq!(face.skin_texture, Some(key(0x05_1647)));
        assert_eq!(face.parts, [0x05_1621, 0x05_150F, 0x0E_C1B2, 0x05_10B2, 0x04_0225, 0x0E_4DA1].map(key));
        assert_eq!((face.sliders.len(), face.sliders[3]), (19, 0.3));
        assert_eq!(face.presets, [16, -1, 16, 12]);
    }

    #[test]
    fn sliders_pull_one_way_or_the_other_and_presets_pick_a_shape() {
        let mut sliders = vec![0.0; 19];
        (sliders[0], sliders[2], sliders[16], sliders[17], sliders[18]) = (0.6, -0.5, 0.4, f32::MAX, f32::MAX);
        let shapes = shapes("BretonRace", &sliders, &[16, -1, 0, 12]);
        let shapes: Vec<_> = shapes.iter().map(|(n, s)| (n.as_str(), *s)).collect();
        assert_eq!(shapes, [("NoseLong", 0.6), ("JawUp", 0.5), ("Underbite", 0.4), ("NoseType16", 1.0), ("LipType12", 1.0)]);
        assert_eq!(super::shapes("BretonRaceVampire", &[], &[]), [("VampireMorph".to_string(), 1.0)]);
        assert_eq!(race_shape("BretonRaceVampire"), "BretonRace");
    }

    #[test]
    fn a_hair_colour_of_nothing_is_none_and_a_cut_short_block_is_no_face() {
        let mut b = real();
        b[4..7].fill(0);
        assert_eq!(read(&b).expect("a face").hair_colour, None);
        let whole = real();
        assert_eq!(read(&whole[..whole.len() - 5]), None);
        assert_eq!(read(&[1; 200]), None);
    }
}
