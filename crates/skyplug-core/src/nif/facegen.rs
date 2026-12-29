//! Changing the head parts (hair, eyes) of a finished face.
//!
//! The game draws a character from a finished face file: one shape for each head part, named by the part's editor id, all under the node
//! `BSFaceGenNiNodeSkinned`, with the hair colour written into the material of each shape that takes it. When the character's record names
//! another hair than the file has, the face is drawn dark, so the two are changed together.

use anyhow::{Context, Result, ensure};

use super::merge::{File, fields, get_i32, name_of, read_file, set_i32, write_file};

const HOLDER: &str = "BSFaceGenNiNodeSkinned";
/// The material kind (`BSLightingShaderProperty`) that is tinted with the hair colour.
const HAIR_TINT: u32 = 6;

/// A copy of the finished face `face` without the shapes named in `gone`, with the shape of each model in `parts` (editor id, the part's
/// own model file) in their place, and with every hair-tinted material in the hair colour `colour` (as the colour's record has it).
/// The parts must hang on bones the face already has.
pub fn change_parts(face: &[u8], gone: &[&str], parts: &[(&str, &[u8])], colour: [u8; 3]) -> Result<Vec<u8>> {
    let mut base = read_file(face).context("the finished face")?;
    let named = |f: &File, want: &str| -> Result<Option<usize>> {
        for (i, b) in f.blocks.iter().enumerate() {
            if name_of(f, b, &fields(&b.ty, &b.data)?) == want {
                return Ok(Some(i));
            }
        }
        Ok(None)
    };
    let holder = named(&base, HOLDER)?.with_context(|| format!("the finished face has no {HOLDER}"))?;
    let (start, end) = fields(&base.blocks[holder].ty, &base.blocks[holder].data)?.children.context("the face's shapes hang under no node")?;
    let mut children: Vec<i32> = (0..(end - start - 4) / 4).map(|k| get_i32(&base.blocks[holder].data, start + 4 + 4 * k)).collect();
    for name in gone {
        let at = named(&base, name)?.with_context(|| format!("the finished face has no '{name}'"))?;
        let before = children.len();
        children.retain(|&c| c != at as i32);
        ensure!(children.len() < before, "'{name}' is not one of the face's shapes");
    }

    for (name, bytes) in parts {
        add_part(&mut base, holder, &mut children, name, bytes).with_context(|| format!("the head part '{name}'"))?;
    }
    let mut list = (children.len() as u32).to_le_bytes().to_vec();
    children.iter().for_each(|c| list.extend_from_slice(&c.to_le_bytes()));
    base.blocks[holder].data.splice(start..end, list);

    // The finished face has twice the record's colour, 128 being 1.
    for b in base.blocks.iter_mut().filter(|b| b.ty == "BSLightingShaderProperty") {
        if b.data.get(..4) == Some(&HAIR_TINT.to_le_bytes()) {
            let at = b.data.len() - 12;
            for (k, c) in colour.iter().enumerate() {
                b.data[at + 4 * k..at + 4 * k + 4].copy_from_slice(&(f32::from(*c) * 2.0 / 255.0).to_le_bytes());
            }
        }
    }
    finish(&base)
}

/// Put the shapes of a head part's model into `base`, under `holder`.
fn add_part(base: &mut File, holder: usize, children: &mut Vec<i32>, name: &str, bytes: &[u8]) -> Result<()> {
    let part = read_file(bytes)?;
    let lays = part.blocks.iter().map(|b| fields(&b.ty, &b.data)).collect::<Result<Vec<_>>>()?;
    let shapes: Vec<usize> = (0..lays.len()).filter(|&i| lays[i].shape).collect();
    ensure!(shapes.len() == 1, "its model has {} shapes; one was expected", shapes.len());
    let root = part.root;
    // Where each of its blocks goes: the root is the face's holder, a bone is the face's bone of the name, anything else is new.
    let mut to = vec![-1i32; part.blocks.len()];
    let mut new = Vec::new();
    let mut todo = vec![shapes[0]];
    to[root] = holder as i32;
    while let Some(i) = todo.pop() {
        if to[i] >= 0 {
            continue;
        }
        if lays[i].node {
            let bone = name_of(&part, &part.blocks[i], &lays[i]);
            let mut found = None;
            for (k, b) in base.blocks.iter().enumerate().filter(|(_, b)| b.ty == "NiNode") {
                if name_of(base, b, &fields(&b.ty, &b.data)?) == bone {
                    found = Some(k as i32);
                }
            }
            to[i] = found.with_context(|| format!("it hangs on the bone '{bone}', which the face doesn't have"))?;
            continue;
        }
        to[i] = (base.blocks.len() + new.len()) as i32;
        new.push(i);
        todo.extend(lays[i].refs.iter().filter_map(|&at| usize::try_from(get_i32(&part.blocks[i].data, at)).ok()).filter(|&r| r < part.blocks.len()));
    }
    for &i in &new {
        let mut data = part.blocks[i].data.clone();
        for &at in &lays[i].refs {
            let old = usize::try_from(get_i32(&data, at)).ok().filter(|&r| r < to.len());
            set_i32(&mut data, at, old.map_or(-1, |r| to[r]));
        }
        for &at in &lays[i].strs {
            let old = usize::try_from(get_i32(&data, at)).ok().and_then(|s| part.strings.get(s)).cloned();
            let text = if i == shapes[0] && lays[i].name == Some(at) { Some(name.to_string()) } else { old };
            let n = text.map_or(-1, |t| {
                base.strings.push(t);
                base.strings.len() as i32 - 1
            });
            set_i32(&mut data, at, n);
        }
        base.blocks.push(super::merge::Raw { ty: part.blocks[i].ty.clone(), data });
    }
    children.push(to[shapes[0]]);
    Ok(())
}

/// The file again, with only the blocks its root reaches and the strings they use.
fn finish(f: &File) -> Result<Vec<u8>> {
    let lays = f.blocks.iter().map(|b| fields(&b.ty, &b.data)).collect::<Result<Vec<_>>>()?;
    let refs = |i: usize| lays[i].refs.iter().filter_map(move |&at| usize::try_from(get_i32(&f.blocks[i].data, at)).ok()).filter(|&r| r < f.blocks.len());
    let mut kept = vec![false; f.blocks.len()];
    let mut todo = vec![f.root];
    while let Some(i) = todo.pop() {
        if !std::mem::replace(&mut kept[i], true) {
            todo.extend(refs(i));
        }
    }
    let mut number = vec![-1i32; f.blocks.len()];
    for (n, i) in (0..kept.len()).filter(|&i| kept[i]).enumerate() {
        number[i] = n as i32;
    }
    let mut table: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for i in (0..kept.len()).filter(|&i| kept[i]) {
        let mut data = f.blocks[i].data.clone();
        for &at in &lays[i].refs {
            let old = usize::try_from(get_i32(&data, at)).ok().filter(|&r| r < number.len());
            set_i32(&mut data, at, old.map_or(-1, |r| number[r]));
        }
        for &at in &lays[i].strs {
            let text = usize::try_from(get_i32(&data, at)).ok().and_then(|s| f.strings.get(s));
            let n = text.map_or(-1, |t| {
                table.iter().position(|x| x == t).unwrap_or_else(|| {
                    table.push(t.clone());
                    table.len() - 1
                }) as i32
            });
            set_i32(&mut data, at, n);
        }
        out.push((f.blocks[i].ty.clone(), data));
    }
    Ok(write_file(f, &out, &table, number[f.root]))
}

#[cfg(test)]
mod tests {
    use super::super::merge::tests::{describe, model, node_block, shape_with_skin};
    use super::*;

    /// A shape with this shader property and no skin.
    fn shape(name: i32, shader: i32) -> Vec<u8> {
        let mut b = shape_with_skin(name, -1);
        let at = b.len() - 12 - 8;
        b[at..at + 4].copy_from_slice(&shader.to_le_bytes());
        b
    }

    /// A material as far as this reads one: the kind, no name, extra data or controller, flags and uv, no texture set, and the tail.
    fn material(kind: u32) -> Vec<u8> {
        let mut b = kind.to_le_bytes().to_vec();
        b.extend_from_slice(&(-1i32).to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&(-1i32).to_le_bytes());
        b.extend_from_slice(&[0; 24]);
        b.extend_from_slice(&(-1i32).to_le_bytes());
        b.extend_from_slice(&[0; 12]);
        b
    }

    #[test]
    fn a_new_hair_takes_the_old_ones_place_under_the_faces_node_in_the_colour_given() {
        let face = model(
            &["Bone", HOLDER, "Head", "OldHair", "Brows"],
            &[
                ("BSFadeNode", node_block(-1, &[], &[1, 2])),
                ("NiNode", node_block(0, &[], &[])),
                ("NiNode", node_block(1, &[], &[3, 5, 7])),
                ("BSTriShape", shape(2, 4)),
                ("BSLightingShaderProperty", material(4)),
                ("BSTriShape", shape(3, 6)),
                ("BSLightingShaderProperty", material(6)),
                ("BSTriShape", shape(4, 8)),
                ("BSLightingShaderProperty", material(6)),
            ],
        );
        let part = model(&["Root", "Curls", "Bone"], &[("NiNode", node_block(0, &[], &[1, 3])), ("BSTriShape", shape(1, 2)), ("BSLightingShaderProperty", material(6)), ("NiNode", node_block(2, &[], &[]))]);
        let new = change_parts(&face, &["OldHair"], &[("NewHair", &part)], [51, 102, 0]).unwrap();
        let blocks = describe(&new);
        let names: Vec<&str> = blocks.iter().filter(|b| b.0 == "BSTriShape").map(|b| b.1.as_str()).collect();
        assert_eq!(names, ["Head", "Brows", "NewHair"], "the old hair is gone and the new one has the part's name");
        assert_eq!(blocks.iter().filter(|b| b.1 == "Bone").count(), 1);
        let held: Vec<&str> = blocks.iter().find(|b| b.1 == HOLDER).unwrap().2.iter().map(|&c| blocks[c as usize].1.as_str()).collect();
        assert_eq!(held, names);
        let f = read_file(&new).unwrap();
        let tints: Vec<[f32; 3]> = f.blocks.iter().filter(|b| b.ty == "BSLightingShaderProperty").map(|b| [12, 8, 4].map(|k| f32::from_le_bytes(b.data[b.data.len() - k..][..4].try_into().unwrap()))).collect();
        assert_eq!(tints, [[0.0; 3], [0.4, 0.8, 0.0], [0.4, 0.8, 0.0]], "only the materials that take the hair colour have it");

        // Taking away what isn't there, and a part on a bone the face hasn't got, are errors.
        assert!(change_parts(&face, &["Beard"], &[], [0; 3]).is_err());
        assert!(change_parts(&part, &[], &[], [0; 3]).is_err());
    }
}
