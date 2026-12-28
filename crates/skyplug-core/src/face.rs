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

/// The player's base record.
const PLAYER_BASE: u32 = 0x7;
/// Change form type 9 is an `NPC_`.
const NPC: u8 = 9;
/// The change flag that says the form has a face block.
const CHANGE_FACE: u32 = 0x800;
const SLIDERS: usize = 19;
const PRESETS: usize = 4;
const MAX_PARTS: usize = 64;
/// How many bytes may follow the block: the sex, and what a mod may have changed after it (outfits).
const MAX_AFTER: usize = 16;

/// How a character looks, as the save has it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Face {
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

/// Read a save file and say how the player looks; `None` if the save doesn't say (the character was never made).
pub fn read_face_from_file(path: &Path) -> Result<Option<Face>> {
    let buf = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    face(&buf).with_context(|| path.display().to_string())
}

/// How the player looks in a save held in memory.
pub fn face(buf: &[u8]) -> Result<Option<Face>> {
    let (forms, found) = find_change_form(buf, NPC, PLAYER_BASE)?;
    let Some((_, data)) = found.filter(|(flags, _)| flags & CHANGE_FACE != 0) else { return Ok(None) };
    find_block(&data, &forms.names()).map(Some).context("couldn't find the player's face in the save")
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
    fn a_hair_colour_of_nothing_is_none_and_a_cut_short_block_is_no_face() {
        let mut b = real();
        b[4..7].fill(0);
        assert_eq!(read(&b).expect("a face").hair_colour, None);
        let whole = real();
        assert_eq!(read(&whole[..whole.len() - 5]), None);
        assert_eq!(read(&[1; 200]), None);
    }
}
