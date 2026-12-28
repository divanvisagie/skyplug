//! Merging several Skyrim SE models into one file (Arcanaeum ADR-0053).
//!
//! A model file is a header (the kinds of block, each block's size, a table of strings), the blocks one after another, and a list of roots.
//! Blocks point at each other by their number in the file, and at names by their number in the string table. Merging is done on the raw
//! blocks: they are copied into one file, the numbers inside them are renumbered, the string tables are made one, and the shapes of every
//! file hang under the first file's root. Bones of the same name (the stand-ins for the skeleton's bones that skinned shapes point at) are
//! shared. Shapes whose names clash are renamed, and what was renamed is returned.
//!
//! Only the block kinds that worn armour is made of are understood (see [`fields`]); any other is an error that names it.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, bail, ensure};

use super::{BS_SSE, Reader, VERSION_SSE};

/// A merged model.
#[derive(Debug, Clone)]
pub struct Merged {
    pub bytes: Vec<u8>,
    /// Shapes that had to be renamed because another file had one of the name: `(file, name it had, name it has now)`.
    pub renamed: Vec<(usize, String, String)>,
    /// Every shape of the merged file, in the order the file has them: which file it came from, the name it had, the name it has and its
    /// number among the shapes (what an addon's texture swaps call the shape's index).
    pub shapes: Vec<MergedShape>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedShape {
    pub file: usize,
    pub name: String,
    pub new_name: String,
    pub index: u32,
}

pub(super) struct Raw {
    pub(super) ty: String,
    pub(super) data: Vec<u8>,
}

pub(super) struct File {
    pub(super) strings: Vec<String>,
    pub(super) blocks: Vec<Raw>,
    pub(super) root: usize,
    pub(super) user_version: u32,
    /// The three short strings of the header (author, process script, export script), as they were.
    pub(super) export: [Vec<u8>; 3],
}

/// Where the numbers inside one block are, as byte offsets in it.
#[derive(Default)]
pub(super) struct Fields {
    /// 32-bit block numbers (-1: none).
    pub(super) refs: Vec<usize>,
    /// 32-bit string numbers (-1: none).
    pub(super) strs: Vec<usize>,
    /// For a node: its list of children, from the count to the end of the last child.
    pub(super) children: Option<(usize, usize)>,
    /// For a node or a shape: where the name is (a string number), so it can be read.
    pub(super) name: Option<usize>,
    pub(super) shape: bool,
    pub(super) node: bool,
    /// For a skin instance with body parts (`BSDismemberSkinInstance`): where each partition's body-part number (a 16-bit slot) is.
    pub(super) parts: Vec<usize>,
}

fn net(r: &mut Reader, f: &mut Fields) -> Result<()> {
    f.strs.push(r.p); // the name
    f.name.get_or_insert(r.p);
    r.i32()?;
    let n = r.u32()? as usize;
    r.fits(n, 4)?;
    for _ in 0..n {
        f.refs.push(r.p); // extra data
        r.i32()?;
    }
    f.refs.push(r.p); // controller
    r.i32()?;
    Ok(())
}

fn av(r: &mut Reader, f: &mut Fields) -> Result<()> {
    net(r, f)?;
    r.skip(4 + 12 + 36 + 4)?; // flags, translation, rotation, scale
    f.refs.push(r.p); // collision object
    r.i32()?;
    Ok(())
}

/// The numbers inside a block of the kinds worn armour is made of.
pub(super) fn fields(ty: &str, data: &[u8]) -> Result<Fields> {
    let mut r = Reader::new(data);
    let r = &mut r;
    let mut f = Fields::default();
    match ty {
        "NiNode" | "BSFadeNode" | "BSMultiBoundNode" | "BSLeafAnimNode" => {
            av(r, &mut f)?;
            let at = r.p;
            let n = r.u32()? as usize;
            r.fits(n, 4)?;
            for _ in 0..n {
                f.refs.push(r.p);
                r.i32()?;
            }
            f.children = Some((at, r.p));
            let effects = r.u32()? as usize;
            r.fits(effects, 4)?;
            for _ in 0..effects {
                f.refs.push(r.p);
                r.i32()?;
            }
            f.node = true;
        }
        "BSTriShape" | "BSSubIndexTriShape" | "BSMeshLODTriShape" | "BSDynamicTriShape" => {
            av(r, &mut f)?;
            r.skip(16)?; // bounding sphere
            for _ in 0..3 {
                f.refs.push(r.p); // skin, shader property, alpha property
                r.i32()?;
            }
            f.shape = true;
        }
        "NiSkinInstance" | "BSDismemberSkinInstance" => {
            for _ in 0..3 {
                f.refs.push(r.p); // skin data, partition, skeleton root
                r.i32()?;
            }
            let n = r.u32()? as usize;
            r.fits(n, 4)?;
            for _ in 0..n {
                f.refs.push(r.p);
                r.i32()?;
            }
            if ty == "BSDismemberSkinInstance" {
                let partitions = r.u32()? as usize;
                r.fits(partitions, 4)?;
                for _ in 0..partitions {
                    r.u16()?; // flags
                    f.parts.push(r.p);
                    r.u16()?;
                }
            }
        }
        "NiSkinData" | "NiSkinPartition" | "BSShaderTextureSet" => {}
        "BSLightingShaderProperty" => {
            r.skip(4)?; // the shader type
            net(r, &mut f)?;
            r.skip(8 + 16)?; // flags, uv offset and scale
            f.refs.push(r.p); // texture set
        }
        "BSEffectShaderProperty" | "NiAlphaProperty" => net(r, &mut f)?,
        "NiStringExtraData" => {
            f.strs.push(0);
            f.strs.push(4);
            ensure!(data.len() >= 8, "an extra data block cut short");
        }
        // Extra data with a name and nothing that points at another block (what follows the name is copied as it is).
        "BSXFlags" | "NiIntegerExtraData" | "BSInvMarker" | "NiFloatExtraData" | "NiBooleanExtraData" | "BSBound" | "BSDecalPlacementVectorExtraData" | "BSConnectPoint::Parents" | "BSConnectPoint::Children" => {
            f.strs.push(0);
            ensure!(data.len() >= 4, "an extra data block cut short");
        }
        "BSBehaviorGraphExtraData" => {
            f.strs.push(0);
            f.strs.push(4); // the behaviour graph file
            ensure!(data.len() >= 8, "an extra data block cut short");
        }
        other => bail!("a {other} block, which merging does not know how to renumber"),
    }
    Ok(f)
}

pub(super) fn read_file(bytes: &[u8]) -> Result<File> {
    let nl = bytes.iter().take(128).position(|&c| c == b'\n').context("no header line")?;
    ensure!(bytes.starts_with(b"Gamebryo File Format") || bytes.starts_with(b"NetImmerse File Format"), "not a NIF file");
    let mut r = Reader::new(bytes);
    r.p = nl + 1;
    ensure!(r.u32()? == VERSION_SSE, "not a NIF of version 20.2.0.7");
    ensure!(r.u8()? == 1, "big-endian NIFs aren't supported");
    let user_version = r.u32()?;
    let block_count = r.u32()? as usize;
    let bs_version = r.u32()?;
    if bs_version != BS_SSE {
        return Err(super::LegacyFormat { bs_version }.into()); // callers can tell an older model from a broken one
    }
    let mut export: [Vec<u8>; 3] = Default::default();
    for e in &mut export {
        let n = r.u8()? as usize;
        *e = r.take(n)?.to_vec();
    }
    let type_count = r.u16()? as usize;
    r.fits(type_count, 4)?;
    let types: Vec<String> = (0..type_count).map(|_| r.sized()).collect::<Result<_>>()?;
    r.fits(block_count, 6)?;
    let type_of: Vec<usize> = (0..block_count).map(|_| r.u16().map(|v| (v & 0x7fff) as usize)).collect::<Result<_>>()?;
    let sizes: Vec<usize> = (0..block_count).map(|_| r.u32().map(|v| v as usize)).collect::<Result<_>>()?;
    let string_count = r.u32()? as usize;
    r.u32()?; // the longest string
    r.fits(string_count, 4)?;
    let strings: Vec<String> = (0..string_count).map(|_| r.sized()).collect::<Result<_>>()?;
    let groups = r.u32()? as usize;
    r.fits(groups, 4)?;
    r.skip(groups * 4)?;
    let mut blocks = Vec::with_capacity(block_count);
    for i in 0..block_count {
        let ty = types.get(type_of[i]).context("a block has an unknown type")?.clone();
        blocks.push(Raw { ty, data: r.take(sizes[i])?.to_vec() });
    }
    let roots = r.u32()? as usize;
    ensure!(roots == 1, "the model has {roots} roots; only a model with one can be merged");
    let root = usize::try_from(r.i32()?).ok().filter(|&i| i < blocks.len()).context("the root is not a block")?;
    Ok(File { strings, blocks, root, user_version, export })
}

pub(super) fn set_i32(data: &mut [u8], at: usize, v: i32) {
    data[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

pub(super) fn get_i32(data: &[u8], at: usize) -> i32 {
    i32::from_le_bytes(data[at..at + 4].try_into().unwrap())
}

/// The name a block has (empty for none), from the file's string table.
pub(super) fn name_of(file: &File, block: &Raw, f: &Fields) -> String {
    f.name.map(|at| get_i32(&block.data, at)).and_then(|i| usize::try_from(i).ok()).and_then(|i| file.strings.get(i)).cloned().unwrap_or_default()
}

/// The body-part number a partition should have so that it is one of the `slots` (bit 0 is slot 30): the slot itself when it is one, else the
/// lowest slot there is. Numbers 30 to 61 are slots and 130 to 161 are the same slots as the game's head parts number them; others are
/// left as they are.
fn retarget(part: u16, slots: u32) -> u16 {
    let (base, slot) = match part {
        30..=61 => (0u16, part - 30),
        130..=161 => (100u16, part - 130),
        _ => return part,
    };
    if slots == 0 || slots >> slot & 1 == 1 {
        return part;
    }
    base + 30 + slots.trailing_zeros() as u16
}

/// Merge the models `files` (the first is the base) into one: all of their shapes under the first one's root. An error if a file is not a
/// Skyrim SE model with one root, or has a kind of block merging does not know.
///
/// With `slots` (the slots the merged model is worn in, bit 0 being slot 30) every skin partition is given a slot that is one of them. The game
/// hides a model's partitions that are in a slot something else being worn takes, so a partition left on a slot the armour does not take (a belt
/// on the back slot, in an armour that has given it up so a backpack can be worn) disappears when that other thing is put on.
pub fn merge(files: &[&[u8]], slots: Option<u32>) -> Result<Merged> {
    ensure!(!files.is_empty(), "there is nothing to merge");
    let parsed: Vec<File> = files.iter().enumerate().map(|(i, b)| read_file(b).with_context(|| format!("model {}", i + 1))).collect::<Result<_>>()?;
    let layouts: Vec<Vec<Fields>> = parsed
        .iter()
        .enumerate()
        .map(|(n, f)| f.blocks.iter().enumerate().map(|(i, b)| fields(&b.ty, &b.data).with_context(|| format!("model {}, block {i} ({})", n + 1, b.ty))).collect::<Result<_>>())
        .collect::<Result<_>>()?;
    for (n, f) in parsed.iter().enumerate() {
        ensure!(layouts[n][f.root].node, "model {}'s root is not a node", n + 1);
    }

    // Every block of every file has a number in the merged file; one that is the same bone as an earlier file's has that one's. Files are
    // laid end to end, the first file's blocks first.
    let base: Vec<usize> = parsed.iter().scan(0, |at, f| Some(std::mem::replace(at, *at + f.blocks.len()))).collect();
    let total: usize = parsed.iter().map(|f| f.blocks.len()).sum();
    let mut target: Vec<usize> = (0..total).collect(); // global number -> the global number it stands for
    let mut bones: HashMap<String, usize> = HashMap::new();
    for (n, f) in parsed.iter().enumerate() {
        for (i, b) in f.blocks.iter().enumerate() {
            let at = base[n] + i;
            let lay = &layouts[n][i];
            if i == f.root {
                target[at] = base[0] + parsed[0].root; // every root is the first's
                continue;
            }
            if b.ty == "NiNode" && lay.children.is_some_and(|(s, e)| e - s == 4) {
                // A node with no children: a stand-in for a bone of the skeleton.
                let name = name_of(f, b, lay);
                if !name.is_empty() {
                    match bones.get(&name) {
                        Some(&first) => target[at] = first,
                        None => {
                            bones.insert(name, at);
                        }
                    }
                }
            }
        }
    }
    let root = base[0] + parsed[0].root;
    let block = |g: usize| -> (usize, usize) {
        let n = base.iter().rposition(|&b| b <= g).unwrap();
        (n, g - base[n])
    };
    // The numbers a block holds, as global numbers.
    let global_refs = |g: usize| -> Vec<usize> {
        let (n, i) = block(g);
        layouts[n][i].refs.iter().filter_map(|&at| usize::try_from(get_i32(&parsed[n].blocks[i].data, at)).ok().filter(|&r| r < parsed[n].blocks.len())).map(|r| target[base[n] + r]).collect()
    };
    // The root's children: its own, then the other roots' (the ones that are not already there).
    let child_list = |g: usize| -> Vec<usize> {
        let (n, i) = block(g);
        let (start, end) = layouts[n][i].children.unwrap();
        (0..(end - start - 4) / 4)
            .filter_map(|k| usize::try_from(get_i32(&parsed[n].blocks[i].data, start + 4 + 4 * k)).ok().filter(|&r| r < parsed[n].blocks.len()))
            .map(|r| target[base[n] + r])
            .collect()
    };
    let mut children = child_list(root);
    for n in 1..parsed.len() {
        for c in child_list(base[n] + parsed[n].root) {
            if !children.contains(&c) && c != root {
                children.push(c);
            }
        }
    }
    // What is kept: what can be reached from the root.
    let mut keep: HashSet<usize> = HashSet::new();
    let mut todo = vec![root];
    while let Some(g) = todo.pop() {
        if !keep.insert(g) {
            continue;
        }
        todo.extend(global_refs(g));
        if g == root {
            todo.extend(children.iter().copied());
        }
    }
    let mut kept: Vec<usize> = keep.into_iter().collect();
    kept.sort_unstable();
    let number: HashMap<usize, i32> = kept.iter().enumerate().map(|(new, &g)| (g, new as i32)).collect();

    // Shape names that clash are renamed (the first of a name keeps it).
    let mut renamed: Vec<(usize, String, String)> = Vec::new();
    let mut names: HashSet<String> = HashSet::new();
    let mut new_name: HashMap<usize, String> = HashMap::new();
    for &g in &kept {
        let (n, i) = block(g);
        let lay = &layouts[n][i];
        if !lay.shape {
            continue;
        }
        let name = name_of(&parsed[n], &parsed[n].blocks[i], lay);
        let mut unique = name.clone();
        let mut k = 2;
        while !names.insert(unique.clone()) {
            unique = format!("{name}_{k}");
            k += 1;
        }
        if unique != name {
            renamed.push((n, name, unique.clone()));
            new_name.insert(g, unique);
        }
    }

    let shapes: Vec<MergedShape> = kept
        .iter()
        .filter(|&&g| layouts[block(g).0][block(g).1].shape)
        .enumerate()
        .map(|(index, &g)| {
            let (n, i) = block(g);
            let name = name_of(&parsed[n], &parsed[n].blocks[i], &layouts[n][i]);
            MergedShape { file: n, new_name: new_name.get(&g).cloned().unwrap_or_else(|| name.clone()), name, index: index as u32 }
        })
        .collect();

    // The new file's strings, in the order they are first used.
    let mut table: Vec<String> = Vec::new();
    let mut table_at: HashMap<String, i32> = HashMap::new();
    let mut intern = |s: &str| -> i32 {
        *table_at.entry(s.to_string()).or_insert_with(|| {
            table.push(s.to_string());
            table.len() as i32 - 1
        })
    };

    // The blocks, with their numbers.
    let mut out: Vec<(String, Vec<u8>)> = Vec::with_capacity(kept.len());
    for &g in &kept {
        let (n, i) = block(g);
        let (file, raw, lay) = (&parsed[n], &parsed[n].blocks[i], &layouts[n][i]);
        let mut data = raw.data.clone();
        for &at in &lay.refs {
            let old = get_i32(&data, at);
            let new = usize::try_from(old).ok().filter(|&r| r < file.blocks.len()).and_then(|r| number.get(&target[base[n] + r]).copied()).unwrap_or(-1);
            set_i32(&mut data, at, new);
        }
        for &at in &lay.strs {
            let old = get_i32(&data, at);
            let text = usize::try_from(old).ok().and_then(|i| file.strings.get(i));
            let new = match (new_name.get(&g), lay.name == Some(at)) {
                (Some(renamed), true) => intern(renamed),
                _ => text.map_or(-1, |t| intern(t)),
            };
            set_i32(&mut data, at, new);
        }
        if let Some(slots) = slots {
            for &at in &lay.parts {
                let old = u16::from_le_bytes(data[at..at + 2].try_into().unwrap());
                data[at..at + 2].copy_from_slice(&retarget(old, slots).to_le_bytes());
            }
        }
        if g == root {
            // The root's children: the new list, in place of its own.
            let (start, end) = lay.children.unwrap();
            let mut list = (children.len() as u32).to_le_bytes().to_vec();
            for c in &children {
                list.extend_from_slice(&number.get(c).copied().unwrap_or(-1).to_le_bytes());
            }
            data.splice(start..end, list);
        }
        out.push((raw.ty.clone(), data));
    }

    let file = write_file(&parsed[0], &out, &table, number[&root]);
    Ok(Merged { bytes: file, renamed, shapes })
}

/// A model file of the blocks `out` (kind, bytes) and strings `table`, with the header of `first` and the block `root` as its root.
pub(super) fn write_file(first: &File, out: &[(String, Vec<u8>)], table: &[String], root: i32) -> Vec<u8> {
    // The file: the header of the first, the kinds of block, sizes, strings, the blocks and the root.
    let mut types: Vec<String> = Vec::new();
    for (ty, _) in out {
        if !types.contains(ty) {
            types.push(ty.clone());
        }
    }
    let mut file = b"Gamebryo File Format, Version 20.2.0.7\n".to_vec();
    file.extend_from_slice(&VERSION_SSE.to_le_bytes());
    file.push(1);
    file.extend_from_slice(&first.user_version.to_le_bytes());
    file.extend_from_slice(&(out.len() as u32).to_le_bytes());
    file.extend_from_slice(&BS_SSE.to_le_bytes());
    for e in &first.export {
        file.push(e.len() as u8);
        file.extend_from_slice(e);
    }
    file.extend_from_slice(&(types.len() as u16).to_le_bytes());
    for t in &types {
        file.extend_from_slice(&(t.len() as u32).to_le_bytes());
        file.extend_from_slice(t.as_bytes());
    }
    for (ty, _) in out {
        file.extend_from_slice(&(types.iter().position(|t| t == ty).unwrap() as u16).to_le_bytes());
    }
    for (_, data) in out {
        file.extend_from_slice(&(data.len() as u32).to_le_bytes());
    }
    file.extend_from_slice(&(table.len() as u32).to_le_bytes());
    file.extend_from_slice(&(table.iter().map(String::len).max().unwrap_or(0) as u32).to_le_bytes());
    for s in table {
        file.extend_from_slice(&(s.len() as u32).to_le_bytes());
        file.extend_from_slice(s.as_bytes());
    }
    file.extend_from_slice(&0u32.to_le_bytes()); // groups
    for (_, data) in out {
        file.extend_from_slice(data);
    }
    file.extend_from_slice(&1u32.to_le_bytes());
    file.extend_from_slice(&root.to_le_bytes());
    file
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A node-like block: name, no extra data (or these), no controller, identity transform, no collision, these children, no effects.
    pub(in crate::nif) fn node_block(name: i32, extra: &[i32], children: &[i32]) -> Vec<u8> {
        let mut b = name.to_le_bytes().to_vec();
        b.extend_from_slice(&(extra.len() as u32).to_le_bytes());
        for e in extra {
            b.extend_from_slice(&e.to_le_bytes());
        }
        b.extend_from_slice(&(-1i32).to_le_bytes()); // controller
        b.extend_from_slice(&0u32.to_le_bytes()); // flags
        for v in [0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 1.0] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&(-1i32).to_le_bytes()); // collision
        b.extend_from_slice(&(children.len() as u32).to_le_bytes());
        for c in children {
            b.extend_from_slice(&c.to_le_bytes());
        }
        b.extend_from_slice(&0u32.to_le_bytes()); // effects
        b
    }

    /// A shape block as far as merging reads one: the node part, a bounding sphere, no skin, shader or alpha property, and then data it ignores.
    fn shape_block(name: i32) -> Vec<u8> {
        shape_with_skin(name, -1)
    }

    pub(in crate::nif) fn shape_with_skin(name: i32, skin: i32) -> Vec<u8> {
        let mut b = node_block(name, &[], &[]);
        b.truncate(b.len() - 8); // a shape has no children or effects
        b.extend_from_slice(&[0u8; 16]);
        b.extend_from_slice(&skin.to_le_bytes());
        for _ in 0..2 {
            b.extend_from_slice(&(-1i32).to_le_bytes());
        }
        b.extend_from_slice(&[7u8; 12]);
        b
    }

    fn flags_block(name: i32) -> Vec<u8> {
        let mut b = name.to_le_bytes().to_vec();
        b.extend_from_slice(&3u32.to_le_bytes());
        b
    }

    /// A model file of these strings and blocks (the first block is the root).
    pub(in crate::nif) fn model(strings: &[&str], blocks: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut types: Vec<&str> = Vec::new();
        for (t, _) in blocks {
            if !types.contains(t) {
                types.push(t);
            }
        }
        let mut f = b"Gamebryo File Format, Version 20.2.0.7\n".to_vec();
        f.extend_from_slice(&VERSION_SSE.to_le_bytes());
        f.push(1);
        f.extend_from_slice(&12u32.to_le_bytes());
        f.extend_from_slice(&(blocks.len() as u32).to_le_bytes());
        f.extend_from_slice(&BS_SSE.to_le_bytes());
        for e in ["tool", "", ""] {
            f.push(e.len() as u8);
            f.extend_from_slice(e.as_bytes());
        }
        f.extend_from_slice(&(types.len() as u16).to_le_bytes());
        for t in &types {
            f.extend_from_slice(&(t.len() as u32).to_le_bytes());
            f.extend_from_slice(t.as_bytes());
        }
        for (t, _) in blocks {
            f.extend_from_slice(&(types.iter().position(|x| x == t).unwrap() as u16).to_le_bytes());
        }
        for (_, d) in blocks {
            f.extend_from_slice(&(d.len() as u32).to_le_bytes());
        }
        f.extend_from_slice(&(strings.len() as u32).to_le_bytes());
        f.extend_from_slice(&(strings.iter().map(|s| s.len()).max().unwrap_or(0) as u32).to_le_bytes());
        for s in strings {
            f.extend_from_slice(&(s.len() as u32).to_le_bytes());
            f.extend_from_slice(s.as_bytes());
        }
        f.extend_from_slice(&0u32.to_le_bytes());
        for (_, d) in blocks {
            f.extend_from_slice(d);
        }
        f.extend_from_slice(&1u32.to_le_bytes());
        f.extend_from_slice(&0i32.to_le_bytes());
        f
    }

    /// What a merged file holds, as (type, name, children) per block.
    pub(in crate::nif) fn describe(bytes: &[u8]) -> Vec<(String, String, Vec<i32>)> {
        let f = read_file(bytes).unwrap();
        f.blocks
            .iter()
            .map(|b| {
                let lay = fields(&b.ty, &b.data).unwrap();
                let name = name_of(&f, b, &lay);
                let kids = lay.children.map(|(s, e)| (0..(e - s - 4) / 4).map(|k| get_i32(&b.data, s + 4 + 4 * k)).collect()).unwrap_or_default();
                (b.ty.clone(), name, kids)
            })
            .collect()
    }

    #[test]
    fn two_models_become_one_with_shared_bones_renamed_shapes_and_nothing_left_over() {
        // A: a root with a bone and a shape "Body". B: a root with the same bone, another bone, and a shape also called "Body", and extra data
        // on its root that has no place in the merged file.
        let a = model(&["Scene Root", "Spine", "Body"], &[("BSFadeNode", node_block(0, &[], &[1, 2])), ("NiNode", node_block(1, &[], &[])), ("BSTriShape", shape_block(2))]);
        let b = model(
            &["Scene Root", "Spine", "Hand", "Body", "BSX"],
            &[
                ("BSFadeNode", node_block(0, &[4], &[1, 2, 3])),
                ("NiNode", node_block(1, &[], &[])),
                ("NiNode", node_block(2, &[], &[])),
                ("BSTriShape", shape_block(3)),
                ("BSXFlags", flags_block(4)),
            ],
        );
        let merged = merge(&[&a, &b], None).unwrap();
        let blocks = describe(&merged.bytes);
        let summary: Vec<(&str, &str)> = blocks.iter().map(|(t, n, _)| (t.as_str(), n.as_str())).collect();
        assert_eq!(summary, [("BSFadeNode", "Scene Root"), ("NiNode", "Spine"), ("BSTriShape", "Body"), ("NiNode", "Hand"), ("BSTriShape", "Body_2")], "one Spine, the second Body renamed, B's root and extra data gone");
        assert_eq!(blocks[0].2, [1, 2, 3, 4], "the root has the children of both, the shared bone once");
        assert_eq!(merged.renamed, [(1, "Body".to_string(), "Body_2".to_string())]);
        // The result is a file in its own right: merging it with itself keeps one of everything and renames nothing it does not have to.
        let again = merge(&[&merged.bytes], None).unwrap();
        assert_eq!(describe(&again.bytes), blocks);
        // A model with a block merging does not know is refused, and the block is named.
        let odd = model(&["Scene Root"], &[("BSFadeNode", node_block(0, &[], &[1])), ("bhkBoxShape", vec![0; 8])]);
        let err = merge(&[&a, &odd], None).unwrap_err();
        assert!(format!("{err:#}").contains("bhkBoxShape"), "{err:#}");
        // Nothing to merge is an error.
        assert!(merge(&[], None).is_err());
    }

    #[test]
    fn partitions_are_given_a_slot_the_merged_model_is_worn_in() {
        let slot = |n: u32| 1u32 << (n - 30);
        let mask = slot(32) | slot(46);
        // A slot that is one of them stays; one that is not becomes the lowest there is; head parts follow the same slots; other numbers stay.
        assert_eq!([32, 46, 47, 33, 60, 131, 134, 5, 200].map(|p| retarget(p, mask)), [32, 46, 32, 32, 32, 132, 132, 5, 200]);
        assert_eq!(retarget(47, 0), 47, "no slots: nothing to move them to");

        // A shape whose skin instance has partitions on 47, 32, head part 131 and a number that is none of them.
        let mut skin = Vec::new();
        for v in [-1i32, -1, -1, 0] {
            skin.extend_from_slice(&v.to_le_bytes());
        }
        skin.extend_from_slice(&4u32.to_le_bytes());
        for part in [47u16, 32, 131, 5] {
            skin.extend_from_slice(&1u16.to_le_bytes());
            skin.extend_from_slice(&part.to_le_bytes());
        }
        let a = model(&["Scene Root", "Belt"], &[("BSFadeNode", node_block(0, &[], &[1])), ("BSTriShape", shape_with_skin(1, 2)), ("BSDismemberSkinInstance", skin)]);
        let parts_of = |bytes: &[u8]| -> Vec<u16> {
            let f = read_file(bytes).unwrap();
            f.blocks.iter().filter(|b| b.ty == "BSDismemberSkinInstance").flat_map(|b| fields(&b.ty, &b.data).unwrap().parts.into_iter().map(|at| u16::from_le_bytes(b.data[at..at + 2].try_into().unwrap()))).collect()
        };
        assert_eq!(parts_of(&merge(&[&a], None).unwrap().bytes), [47, 32, 131, 5], "as they were");
        assert_eq!(parts_of(&merge(&[&a], Some(mask)).unwrap().bytes), [32, 32, 132, 5], "in the slots the model is worn in");
    }

    #[test]
    fn extra_data_with_only_a_name_merges_and_an_older_model_is_refused_as_such() {
        // A shape with a decal-placement extra data block, as a backpack's mesh has.
        let mut decal = 2i32.to_le_bytes().to_vec(); // its name: the string "Decal"
        decal.extend_from_slice(&[0u8; 8]);
        let shape = {
            let mut b = shape_block(1);
            // one extra data reference (block 2) in place of none: rebuild with the list
            let mut with = 1i32.to_le_bytes().to_vec();
            with.extend_from_slice(&1u32.to_le_bytes());
            with.extend_from_slice(&2i32.to_le_bytes());
            with.extend_from_slice(&b.split_off(8));
            with
        };
        let a = model(&["Scene Root", "Pack", "Decal"], &[("BSFadeNode", node_block(0, &[], &[1])), ("BSTriShape", shape), ("BSDecalPlacementVectorExtraData", decal)]);
        let merged = merge(&[&a], None).unwrap();
        let blocks = describe(&merged.bytes);
        assert_eq!(blocks.iter().map(|(t, ..)| t.as_str()).collect::<Vec<_>>(), ["BSFadeNode", "BSTriShape", "BSDecalPlacementVectorExtraData"], "the extra data comes with its shape");
        // A model of the older format is an error that says so.
        let mut old = a.clone();
        let at = old.windows(4).position(|w| w == BS_SSE.to_le_bytes()).unwrap();
        old[at..at + 4].copy_from_slice(&83u32.to_le_bytes());
        let err = merge(&[&old], None).unwrap_err();
        assert!(err.downcast_ref::<super::super::LegacyFormat>().is_some(), "{err:#}");
    }

    /// A file under `data` found whatever the case of its folders and name (the files of a game on Linux are not all in one case).
    fn find(data: &std::path::Path, rel: &str) -> Option<Vec<u8>> {
        let mut at = data.to_path_buf();
        for part in rel.split('/') {
            at = std::fs::read_dir(&at).ok()?.flatten().find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(part))?.path();
        }
        std::fs::read(at).ok()
    }

    /// With the models of a real install (`DATA=<Data dir>`): merge worn armour of several pieces and check, with the reader, that every shape
    /// came through with its vertices, triangles, bones, textures and slots. Reads only.
    #[test]
    #[ignore = "needs DATA=<Data dir>"]
    fn real_armour_models_merge_without_losing_a_shape() {
        let data = std::path::PathBuf::from(std::env::var("DATA").expect("DATA=<Data dir>"));
        let wanted = [
            "meshes/dx/druid/dx_druid_cape_1.nif",
            "meshes/dx/druid/dx_druid_quiverbelt_1.nif",
            "meshes/dx/druid/dx_druid_top_1.nif",
            "meshes/dx/druid/dx_druid_bracers_1.nif",
            "meshes/dx/druid/dx_druid_pantiesa_1.nif",
            "meshes/clothes/topsandbottoms/casualpirate/f/belt_1.nif",
        ];
        let files: Vec<(String, Vec<u8>)> = wanted.iter().filter_map(|w| find(&data, w).map(|b| (w.to_string(), b))).collect();
        assert!(files.len() >= 2, "found only {} of the models", files.len());
        let originals: Vec<crate::nif::Nif> = files.iter().map(|(_, b)| crate::nif::parse(b).unwrap()).collect();
        // The slots of the group the user wears them as (32, 46, 49, 53, 54, 60): no partition is left on another.
        let slots: u32 = [32u32, 46, 49, 53, 54, 60].iter().fold(0, |m, n| m | 1 << (n - 30));
        let merged = merge(&files.iter().map(|(_, b)| b.as_slice()).collect::<Vec<_>>(), Some(slots)).unwrap();
        if let Some(out) = std::env::var_os("OUT") {
            std::fs::write(out, &merged.bytes).unwrap();
        }
        let result = crate::nif::parse(&merged.bytes).unwrap();
        let parts: std::collections::BTreeSet<u16> = crate::nif::parse(&merged.bytes).unwrap().meshes.iter().flat_map(|m| m.body_parts.clone()).collect();
        println!("partition slots in the merged model: {parts:?}");
        assert!(parts.iter().all(|&p| slots >> (p - 30) & 1 == 1 || !(30..=61).contains(&p)), "partitions outside the group's slots: {parts:?}");
        println!("{} models, {} shapes in, {} bytes out; renamed {:?}", files.len(), originals.iter().map(|n| n.meshes.len()).sum::<usize>(), merged.bytes.len(), merged.renamed);
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        assert_eq!(result.meshes.len(), originals.iter().map(|n| n.meshes.len()).sum::<usize>(), "every shape is there");
        for (n, original) in originals.iter().enumerate() {
            for m in &original.meshes {
                let now = merged.renamed.iter().find(|(f, was, _)| *f == n && was == &m.name).map(|(_, _, now)| now.clone()).unwrap_or_else(|| m.name.clone());
                let got = result.meshes.iter().find(|g| g.name == now).unwrap_or_else(|| panic!("{} of {} is missing", now, files[n].0));
                assert_eq!((got.positions.len(), got.triangles.len()), (m.positions.len(), m.triangles.len()), "{now}: vertices and triangles");
                assert_eq!(got.positions, m.positions, "{now}: the vertices are where they were");
                assert_eq!(got.textures, m.textures, "{now}: the textures");
                assert_eq!(got.body_parts.len(), m.body_parts.len(), "{now}: the same partitions (their slots are set to the group's)");
                assert_eq!(got.skinned, m.skinned);
                let bones = |m: &crate::nif::Mesh| m.skin.as_ref().map(|s| s.bone_names().map(String::from).collect::<Vec<_>>());
                assert_eq!(bones(got), bones(m), "{now}: the same bones in the same order");
            }
        }
        // And it is a file the merge can take again.
        assert!(merge(&[&merged.bytes, &files[0].1], None).is_ok());
    }
}
