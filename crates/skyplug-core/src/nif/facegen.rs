//! Changing the head parts (hair, eyes) of a finished face.
//!
//! The game draws a character from a finished face file: one shape for each head part, named by the part's editor id, all under the node
//! `BSFaceGenNiNodeSkinned`, with the hair colour written into the material of each shape that takes it. When the character's record names
//! another hair than the file has, the face is drawn dark, so the two are changed together.

//!
//! Hair that moves (HDT-SMP) hangs on bones of its own. For such a character the physics plugin opens the finished face file itself: it reads the
//! settings' path from extra data on the root, and adds the bones it finds in the file to the skeleton, those under the head's bone by where
//! they are under it (hdtSMP64's `processGeometry` and `doSkeletonMerge`). So the bones go in as the part's own model has them.

use anyhow::{Context, Result, ensure};

use super::Transform;
use super::merge::{File, Fields, Raw, fields, get_i32, name_of, read_file, set_i32, write_file};

const HOLDER: &str = "BSFaceGenNiNodeSkinned";
const HEAD_BONE: &str = "NPC Head [Head]";
/// The name of the extra data that has the path of a model's physics settings.
const PHYSICS: &str = "HDT Skinned Mesh Physics Object";
/// The material kind (`BSLightingShaderProperty`) that is tinted with the hair colour.
const HAIR_TINT: u32 = 6;

/// A copy of the finished face `face` without the shapes named in `gone`, with the shape of each model in `parts` (editor id, the part's
/// own model file) in their place, and with every hair-tinted material in the hair colour `colour` (as the colour's record has it).
/// Bones the parts hang on and the face doesn't have are added, and the settings of their physics.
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

    let mut physics: Vec<String> = Vec::new();
    for (name, bytes) in parts {
        add_part(&mut base, holder, &mut children, &mut physics, name, bytes).with_context(|| format!("the head part '{name}'"))?;
    }
    let mut list = (children.len() as u32).to_le_bytes().to_vec();
    children.iter().for_each(|c| list.extend_from_slice(&c.to_le_bytes()));
    base.blocks[holder].data.splice(start..end, list);

    for path in physics {
        let text = [PHYSICS, path.as_str()].map(|t| {
            base.strings.push(t.to_string());
            base.strings.len() as i32 - 1
        });
        base.blocks.push(Raw { ty: "NiStringExtraData".into(), data: text.iter().flat_map(|i| i.to_le_bytes()).collect() });
        let (at, root) = (base.blocks.len() as i32 - 1, base.root);
        let data = &mut base.blocks[root].data;
        // A node: its name, how many extra data blocks, their numbers.
        let count = get_i32(data, 4);
        set_i32(data, 4, count + 1);
        let end = 8 + 4 * usize::try_from(count).context("the root's extra data")?;
        data.splice(end..end, at.to_le_bytes());
    }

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
fn add_part(base: &mut File, holder: usize, children: &mut Vec<i32>, physics: &mut Vec<String>, name: &str, bytes: &[u8]) -> Result<()> {
    let mut part = read_file(bytes)?;
    bare_shapes(&mut part)?;
    as_face_shapes(&mut part)?;
    let part = part;
    let text = |i: i32| usize::try_from(i).ok().and_then(|i| part.strings.get(i));
    for b in part.blocks.iter().filter(|b| b.ty == "NiStringExtraData" && b.data.len() >= 8) {
        if let (Some(kind), Some(path)) = (text(get_i32(&b.data, 0)), text(get_i32(&b.data, 4))) {
            if kind == PHYSICS && !physics.contains(path) {
                physics.push(path.clone());
            }
        }
    }
    let lays = part.blocks.iter().map(|b| fields(&b.ty, &b.data)).collect::<Result<Vec<_>>>()?;
    let shapes: Vec<usize> = (0..lays.len()).filter(|&i| lays[i].shape).collect();
    ensure!(shapes.len() == 1, "its model has {} shapes; one was expected", shapes.len());
    let root = part.root;
    add_bones(base, &part, &lays)?;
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
        base.blocks.push(Raw { ty: part.blocks[i].ty.clone(), data });
    }
    children.push(to[shapes[0]]);
    Ok(())
}

/// The bones of a part's model that the face doesn't have. One under the head's bone goes where it is under it; any other goes under the root,
/// where it is in the model, as the Creation Kit puts all of them.
fn add_bones(base: &mut File, part: &File, lays: &[Fields]) -> Result<()> {
    let kids = |i: usize| -> Vec<usize> {
        let Some((start, end)) = lays[i].children else { return Vec::new() };
        (0..(end - start - 4) / 4).filter_map(|k| usize::try_from(get_i32(&part.blocks[i].data, start + 4 + 4 * k)).ok()).filter(|&c| c < part.blocks.len() && lays[c].node).collect()
    };
    let mut have = std::collections::HashMap::new();
    for (i, b) in base.blocks.iter().enumerate().filter(|(_, b)| b.ty == "NiNode") {
        have.insert(name_of(base, b, &fields(&b.ty, &b.data)?), i);
    }
    // Each bone with where its parent is in the model, whether it is under the head's bone, and its parent's name.
    let mut todo: Vec<(usize, Transform, bool, String)> = kids(part.root).into_iter().map(|c| (c, Transform::IDENT, false, String::new())).collect();
    let mut steps = 0;
    while let Some((i, above, under_head, parent)) = todo.pop() {
        steps += 1;
        ensure!(steps <= part.blocks.len(), "the bones go round in a circle");
        let block = &part.blocks[i];
        let bone = name_of(part, block, &lays[i]);
        let at = 8 + 4 * usize::try_from(get_i32(&block.data, 4)).context("extra data")? + 8; // past the controller and the flags
        let float = |o: usize| f32::from_le_bytes(block.data[o..o + 4].try_into().unwrap());
        let local = Transform { t: std::array::from_fn(|k| float(at + 4 * k)), r: std::array::from_fn(|r| std::array::from_fn(|c| float(at + 12 + 4 * (3 * r + c)))), s: float(at + 48) };
        let world = above.then(&local);
        if !bone.is_empty() && !have.contains_key(&bone) {
            let (to, place) = match have.get(&parent) {
                Some(&p) if under_head => (p, &local),
                _ => (base.root, &world),
            };
            base.strings.push(bone.clone());
            let mut data = (base.strings.len() as i32 - 1).to_le_bytes().to_vec();
            data.extend_from_slice(&0u32.to_le_bytes()); // extra data
            data.extend_from_slice(&(-1i32).to_le_bytes()); // controller
            data.extend_from_slice(&0xEu32.to_le_bytes()); // flags, as the face's own bones have them
            let numbers = place.t.iter().chain(place.r.iter().flatten()).chain(std::iter::once(&place.s));
            numbers.for_each(|v| data.extend_from_slice(&v.to_le_bytes()));
            data.extend_from_slice(&(-1i32).to_le_bytes()); // collision
            data.extend_from_slice(&[0; 8]); // children and effects
            base.blocks.push(Raw { ty: "NiNode".into(), data });
            let new = base.blocks.len() - 1;
            have.insert(bone.clone(), new);
            let list = fields(&base.blocks[to].ty, &base.blocks[to].data)?.children.context("a bone's parent holds nothing")?;
            // The game takes the root's last child as the face, and turns down a file whose head parts aren't in it (the face is
            // then black): a bone goes in before it.
            let face = have.get(HOLDER).map(|&f| f as i32);
            let data = &mut base.blocks[to].data;
            let end = (list.0 + 4..list.1).step_by(4).find(|&o| Some(get_i32(data, o)) == face).unwrap_or(list.1);
            let count = get_i32(data, list.0);
            set_i32(data, list.0, count + 1);
            data.splice(end..end, (new as i32).to_le_bytes());
        }
        let under = under_head || bone == HEAD_BONE;
        todo.extend(kids(i).into_iter().map(|c| (c, world, under, bone.clone())));
    }
    Ok(())
}

/// Take the extra data off the shapes: RaceMenu's body shapes (`BODYTRI`) and the like, which are for worn things.
fn bare_shapes(part: &mut File) -> Result<()> {
    for b in &mut part.blocks {
        if fields(&b.ty, &b.data)?.shape {
            let count = usize::try_from(get_i32(&b.data, 4)).context("extra data")?;
            b.data.drain(8..8 + 4 * count);
            set_i32(&mut b.data, 4, 0);
        }
    }
    Ok(())
}

/// A face file's shapes are `BSDynamicTriShape`s, whose positions are in the shape; a head part's model can have plain `BSTriShape`s, with
/// them among the other vertex data in the skin partition. The numbers are the same, in another place: the first 16 bytes of each
/// vertex (the position, and a part of the bitangent) move.
fn as_face_shapes(part: &mut File) -> Result<()> {
    const POSITIONS: u64 = 1 << 44;
    const FULL_PRECISION: u64 = 0x400 << 44;
    for i in 0..part.blocks.len() {
        if part.blocks[i].ty != "BSTriShape" {
            continue;
        }
        let shape = &part.blocks[i].data;
        let refs = fields("BSTriShape", shape)?.refs;
        let [.., skin, _, _] = refs[..] else { anyhow::bail!("a shape without a skin") };
        if get_i32(shape, skin) < 0 {
            continue; // it hangs on no bones, and stays as it is
        }
        let desc_at = skin + 12;
        let word = |b: &[u8], at: usize| -> Result<u64> { Ok(u64::from_le_bytes(b.get(at..at + 8).context("a shape cut short")?.try_into()?)) };
        let size_at = desc_at + 12;
        ensure!(shape.len() == size_at + 8 && get_i32(shape, size_at) == 0, "a shape with its vertices in itself, not in a skin partition");
        let desc = word(shape, desc_at)?;
        let instance = part.blocks.get(usize::try_from(get_i32(shape, skin)).context("a shape without a skin")?).context("no such skin")?;
        let partition = usize::try_from(get_i32(&instance.data, 4)).ok().filter(|&p| part.blocks.get(p).is_some_and(|b| b.ty == "NiSkinPartition")).context("a skin without a partition")?;

        let old = &part.blocks[partition].data;
        let (parts, bytes, size) = (get_i32(old, 0) as usize, get_i32(old, 4) as usize, get_i32(old, 8) as usize);
        ensure!(size > 16 && bytes % size == 0 && desc & POSITIONS != 0 && word(old, 12)? == desc && size == 4 * (desc & 0xF) as usize, "vertices laid out in a way that isn't known");
        let vertices = old.get(20..20 + bytes).context("vertices cut short")?;
        // Every offset in the layout (UV, second UV, normal, tangent, colour, ..., skin: four bits each, in fours of bytes) comes down by
        // four fours; one that is 0 isn't there.
        let mut new = (desc & !POSITIONS | FULL_PRECISION) & !0xFF | (desc & 0xF) - 4 | 4 << 4;
        for shift in (8..44).step_by(4) {
            let v = desc >> shift & 0xF;
            if v != 0 {
                ensure!(v >= 4, "vertices laid out in a way that isn't known");
                new = new & !(0xF << shift) | (v - 4) << shift;
            }
        }
        let mut data = (parts as u32).to_le_bytes().to_vec();
        data.extend_from_slice(&((bytes / size * (size - 16)) as u32).to_le_bytes());
        data.extend_from_slice(&((size - 16) as u32).to_le_bytes());
        data.extend_from_slice(&new.to_le_bytes());
        vertices.chunks_exact(size).for_each(|v| data.extend_from_slice(&v[16..]));
        // Each partition names the layout again.
        let mut rest = old[20 + bytes..].to_vec();
        let mut at = 0;
        for _ in 0..parts {
            let short = |b: &[u8], o: usize| -> Result<usize> { Ok(usize::from(u16::from_le_bytes(b.get(o..o + 2).context("a partition cut short")?.try_into()?))) };
            let [nv, nt, nb, ns, weights] = [0, 2, 4, 6, 8].map(|o| short(&rest, at + o));
            let (nv, nt, nb, ns, weights) = (nv?, nt?, nb?, ns?, weights?);
            ensure!(ns == 0, "triangle strips");
            at += 10 + 2 * nb;
            for long in [2 * nv, 4 * nv * weights, 6 * nt, nv * weights] {
                at += 1 + if *rest.get(at).context("a partition cut short")? != 0 { long } else { 0 };
            }
            at += 2;
            ensure!(word(&rest, at)? == desc, "a partition laid out otherwise than its vertices");
            rest[at..at + 8].copy_from_slice(&new.to_le_bytes());
            at += 8 + 6 * nt;
        }
        ensure!(at == rest.len(), "{} bytes after the partitions", rest.len() as i64 - at as i64);
        data.extend_from_slice(&rest);
        let positions: Vec<u8> = vertices.chunks_exact(size).flat_map(|v| v[..16].iter().copied()).collect();
        let count = u16::try_from(bytes / size)?;
        part.blocks[partition].data = data;
        let shape = &mut part.blocks[i];
        shape.ty = "BSDynamicTriShape".into();
        shape.data[desc_at..desc_at + 8].copy_from_slice(&new.to_le_bytes());
        shape.data[desc_at + 8..desc_at + 10].copy_from_slice(&0u16.to_le_bytes()); // no triangles or vertex data in the shape,
        shape.data[desc_at + 10..desc_at + 12].copy_from_slice(&count.to_le_bytes()); // but the number of vertices
        shape.data.extend_from_slice(&(positions.len() as u32).to_le_bytes());
        shape.data.extend_from_slice(&positions);
    }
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

    /// `node_block` at a place.
    fn node_at(name: i32, extra: &[i32], children: &[i32], t: [f32; 3]) -> Vec<u8> {
        let mut b = node_block(name, extra, children);
        let at = 8 + 4 * extra.len() + 8;
        t.iter().enumerate().for_each(|(k, v)| b[at + 4 * k..at + 4 * k + 4].copy_from_slice(&v.to_le_bytes()));
        b
    }

    #[test]
    fn hair_with_bones_of_its_own_brings_them_and_its_physics_and_takes_the_faces_kind_of_shape() {
        let face = model(&[HEAD_BONE, HOLDER], &[("BSFadeNode", node_block(-1, &[], &[1, 2])), ("NiNode", node_at(0, &[], &[], [0.0, 0.0, 120.0])), ("NiNode", node_block(1, &[], &[]))]);
        // Two vertices: position and bitangent, UV, normal, tangent (28 bytes), as the pack's hairs have them but for the weights.
        let old: u64 = 0x1B << 44 | 6 << 20 | 5 << 16 | 4 << 8 | 7;
        let vertices: Vec<u8> = (0..56).collect();
        let mut partition = [1u32, 56, 28].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>();
        partition.extend_from_slice(&old.to_le_bytes());
        partition.extend_from_slice(&vertices);
        partition.extend_from_slice(&[2, 0, 0, 0, 1, 0, 0, 0, 1, 0]); // two vertices, no triangles, a bone, no strips, a weight each
        partition.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]); // the bone; no lists; level of detail
        partition.extend_from_slice(&old.to_le_bytes());
        let mut shape = shape_with_skin(4, 6);
        shape.truncate(shape.len() - 12);
        shape.extend_from_slice(&old.to_le_bytes());
        shape.extend_from_slice(&[0; 12]);
        let skin = [-1i32, 7, 0, 1, 3].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>();
        let extra = [5i32, 6].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>();
        let hair = model(
            &["Root", HEAD_BONE, "Strand 1", "Strand 2", "Hair", PHYSICS, "meshes\\hair.xml", "Knee"],
            &[
                ("NiNode", node_block(0, &[8], &[1, 4, 5])),
                ("NiNode", node_at(1, &[], &[2], [0.0, 0.0, 121.0])),
                ("NiNode", node_at(2, &[], &[3], [1.0, 0.0, 0.0])),
                ("NiNode", node_at(3, &[], &[], [2.0, 0.0, 0.0])),
                ("NiNode", node_at(7, &[], &[], [5.0, 0.0, 30.0])),
                ("BSTriShape", shape),
                ("NiSkinInstance", skin),
                ("NiSkinPartition", partition),
                ("NiStringExtraData", extra),
            ],
        );
        let new = change_parts(&face, &[], &[("Mine", &hair), ("Twice", &hair)], [0; 3]).unwrap();
        let blocks = describe(&new);
        let kids = |n: &str| blocks.iter().find(|b| b.1 == n).unwrap().2.iter().map(|&c| blocks[c as usize].1.as_str()).collect::<Vec<_>>();
        assert_eq!((kids(HEAD_BONE), kids("Strand 1"), kids(HOLDER)), (vec!["Strand 1"], vec!["Strand 2"], vec!["Mine", "Twice"]), "the strand is under the head's bone, once");
        assert_eq!(blocks[0].2.iter().map(|&c| blocks[c as usize].1.as_str()).collect::<Vec<_>>(), [HEAD_BONE, "Knee", HOLDER], "another bone is under the root, before the face");
        let f = read_file(&new).unwrap();
        let of = |ty: &str| f.blocks.iter().filter(|b| b.ty == ty).map(|b| b.data.clone()).collect::<Vec<_>>();
        assert_eq!(of("NiStringExtraData").len(), 1, "one physics file");
        assert_eq!(get_i32(&f.blocks[f.root].data, 4), 1);
        assert!(of("BSTriShape").is_empty());
        let shape = &of("BSDynamicTriShape")[0];
        assert_eq!(shape[shape.len() - 36..], [&32u32.to_le_bytes()[..], &vertices[..16], &vertices[28..44]].concat()[..], "the positions are in the shape");
        let partition = &of("NiSkinPartition")[0];
        let layout = u64::from_le_bytes(partition[12..20].try_into().unwrap());
        assert_eq!(layout, 0x41A << 44 | 2 << 20 | 1 << 16 | 0x43);
        assert_eq!(partition[20..44], [&vertices[16..28], &vertices[44..56]].concat()[..]);
        assert_eq!(partition[partition.len() - 8..], layout.to_le_bytes());
    }
}
