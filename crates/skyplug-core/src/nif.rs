//! Reading Skyrim Special Edition `.nif` models into meshes a renderer can
//! draw: positions, normals, UVs, vertex colours, triangles, the texture
//! paths and the few material flags that decide how it looks.
//!
//! Skyrim SE's format is read (NIF 20.2.0.7, Bethesda stream version 100), and
//! Skyrim LE's (stream version 83) too: the game loads LE models, so a preview
//! that skipped them would show an outfit with pieces missing. The two differ in
//! where a skinned shape keeps its vertices (SE: in the skin partition; LE: in
//! `NiTriShapeData`, with only the weights in the skin partition); everything
//! else this reads is laid out the same. Other stream versions are refused with a
//! [`LegacyFormat`] error. Nothing is written or converted.
//!
//! What it reads: the node tree (with transforms), `BSTriShape` and its
//! SE variants, the older `NiTriShape` with `NiTriShapeData`, skinned shapes
//! whose geometry lives in `NiSkinPartition`, `BSLightingShaderProperty`
//! with its texture set, `BSEffectShaderProperty`'s source texture, and
//! `NiAlphaProperty`.
//!
//! What it doesn't: skeletons and skinning weights (skinned meshes come out
//! in the pose they're stored in, with the shape's own transform applied, which
//! is the upright body pose), animation,
//! collision, particles, facegen morphs (a face or hair's `BSDynamicTriShape` is drawn as stored,
//! from its dynamic positions) and strips.
//! A block it can't read is skipped by its declared size, noted in
//! [`Nif::warnings`], and the rest of the file still loads; block types that
//! look like geometry but aren't handled are listed in [`Nif::unsupported`].
//!
//! Malformed input gives an error or a warning, never a panic, and no
//! allocation is sized by a number in the file without checking it fits in
//! the file first.

use std::collections::{HashMap, HashSet};
use std::fmt;

use anyhow::{Context, Result, ensure, bail};

mod facegen;
mod merge;
pub use merge::{Merged, MergedShape, merge};
pub use facegen::change_parts;

const VERSION_SSE: u32 = 0x1402_0007;
const BS_SSE: u32 = 100;
const BS_LE: u32 = 83;

/// Texture slots in [`Mesh::textures`], as `BSShaderTextureSet` orders them.
pub mod slot {
    pub const DIFFUSE: usize = 0;
    pub const NORMAL: usize = 1;
    /// Glow map, or skin/face tint, depending on the shader type.
    pub const GLOW: usize = 2;
    pub const HEIGHT: usize = 3;
    pub const ENVIRONMENT: usize = 4;
    pub const ENVIRONMENT_MASK: usize = 5;
    pub const SUBSURFACE: usize = 6;
    pub const SPECULAR: usize = 7;
}

/// The file is a Skyrim LE (or other pre-SE) model: not drawn, since its
/// vertex data and skinning differ from SE's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyFormat {
    /// The Bethesda stream version: 83 for Skyrim LE.
    pub bs_version: u32,
}

impl fmt::Display for LegacyFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.bs_version == BS_LE {
            write!(f, "Skyrim LE model (NIF stream version {}), not Skyrim SE's {}", self.bs_version, BS_SSE)
        } else {
            write!(f, "NIF stream version {} isn't Skyrim SE's ({})", self.bs_version, BS_SSE)
        }
    }
}

impl std::error::Error for LegacyFormat {}

/// A parsed model.
#[derive(Debug, Default)]
pub struct Nif {
    /// Every shape reachable from the root, in file order.
    pub meshes: Vec<Mesh>,
    /// Blocks that couldn't be read and were skipped, with why.
    pub warnings: Vec<String>,
    /// Block types that probably carry visible geometry but aren't handled
    /// (so something may be missing from `meshes`). Deduplicated, sorted.
    pub unsupported: Vec<String>,
    /// Every named node (bones among them) with its transform in the model's own space, in file
    /// order. A skeleton model's nodes make a [`Skeleton`].
    pub nodes: Vec<(String, Transform)>,
    /// For each of `nodes`, which of them it hangs under, if any.
    pub node_parents: Vec<Option<usize>>,
}

/// Alpha handling from `NiAlphaProperty`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Alpha {
    pub blend: bool,
    pub test: bool,
    /// Alpha test cut-off, 0 to 255.
    pub threshold: u8,
}

/// The shine of a default-shader (type 0) `BSLightingShaderProperty` that has the specular flag
/// (shader flags 1, bit 0).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Specular {
    pub color: [f32; 3],
    /// How much of the specular colour is added (0 is none).
    pub strength: f32,
    /// The highlight's tightness: higher is smaller and sharper.
    pub glossiness: f32,
}

/// One drawable shape.
#[derive(Debug, Clone, Default)]
pub struct Mesh {
    pub name: String,
    pub positions: Vec<[f32; 3]>,
    /// Same length as `positions`, or empty.
    pub normals: Vec<[f32; 3]>,
    /// Same length as `positions`, or empty. `v` runs top to bottom, as in DDS files.
    pub uvs: Vec<[f32; 2]>,
    /// RGBA, same length as `positions`, or empty.
    pub colors: Vec<[u8; 4]>,
    pub triangles: Vec<[u16; 3]>,
    /// Texture paths by [`slot`], as stored (any case, backslashes). Empty
    /// string for an unused slot; empty list for a shape with no material.
    pub textures: Vec<String>,
    /// `BSLightingShaderProperty`'s shader type (0 default, 1 environment
    /// map, 5 skin tint, 6 hair tint, ...), or `None` for other materials.
    pub shader_type: Option<u32>,
    pub alpha: Option<Alpha>,
    /// The shape's shine, when its shader has the specular flag. The game takes how much of it each
    /// point gets from the alpha of the normal map ([`slot::NORMAL`]).
    pub specular: Option<Specular>,
    /// The normal map ([`slot::NORMAL`]) is in model space (shader flag `Model_Space_Normals`, 0x1000 of flags 1), as the
    /// body's are: red, blue and green are the model's x, y and z, not a tangent frame's.
    pub model_space_normals: bool,
    /// Drawn from both sides.
    pub double_sided: bool,
    /// The file marks the shape hidden; consumers usually skip these.
    pub hidden: bool,
    /// The shape has no shader at all, so there is nothing to draw it with. The collision shapes HDT-SMP physics uses in an armour are
    /// made like this: they move with the character, unseen. A shape whose shader this reader doesn't know is not one of them.
    pub no_shader: bool,
    /// The shape is skinned to a skeleton. Its vertices are in the pose they're
    /// stored in; no bone weights are applied. Node transforms are baked in either way.
    pub skinned: bool,
    /// The body-part number of each of the shape's skin partitions (`BSDismemberSkinInstance`):
    /// 30 to 61 is a biped slot, and 130 to 161 are the same slots as the game's head parts
    /// number them. Empty for a shape with no such partitions. The game only draws a partition
    /// whose slot is among the slots of the armour addon wearing the model.
    pub body_parts: Vec<u16>,
    /// What the game needs to pose the shape on a skeleton; `None` for shapes with no skin data.
    /// [`Mesh::pose`] uses it. `positions` and `normals` are the stored pose.
    pub skin: Option<Skin>,
    /// The transform that was baked into `positions` (the shape's own and its parents'), kept to take a change to the positions back
    /// to the vertices as stored ([`Mesh::moved_in_file`]).
    pub world: Option<Transform>,
}

/// A skinned shape's bones, bind transforms and per-vertex weights, with its vertices as stored
/// in the shape (before any transform).
#[derive(Debug, Clone)]
pub struct Skin {
    local_positions: Vec<[f32; 3]>,
    local_normals: Vec<[f32; 3]>,
    bones: Vec<SkinBone>,
    weights: Vec<[f32; 4]>,
    indices: Vec<[u8; 4]>,
}

/// One bone of a skin.
#[derive(Debug, Clone)]
pub struct SkinBone {
    /// The bone's node name, like `NPC L Thigh [LThg]`.
    pub name: String,
    /// From the skin's space to the bone's, at the pose the model was made in.
    bind: Transform,
    /// The bone's own transform in this model, for a bone the skeleton doesn't have.
    file_world: Transform,
}

impl Skin {
    /// The names of the bones, in the order vertices index them.
    pub fn bone_names(&self) -> impl Iterator<Item = &str> {
        self.bones.iter().map(|b| b.name.as_str())
    }
}

/// The bones of a skeleton, by name, with their transforms: what the game moves skinned models
/// by. Made from a skeleton model such as `skeleton_female.nif`.
#[derive(Debug, Clone, Default)]
pub struct Skeleton {
    bones: HashMap<String, Transform>,
    /// The bone each hangs under.
    parents: HashMap<String, String>,
}

impl Skeleton {
    /// The named nodes of a parsed skeleton model.
    pub fn from_nif(nif: &Nif) -> Self {
        let name = |i: usize| nif.nodes[i].0.to_ascii_lowercase();
        let parents = nif.node_parents.iter().enumerate().filter_map(|(i, p)| Some((name(i), name((*p)?)))).collect();
        Skeleton { bones: nif.nodes.iter().map(|(n, t)| (n.to_ascii_lowercase(), *t)).collect(), parents }
    }

    /// A skeleton from named transforms, for tests and tools that build one by hand.
    pub fn from_bones(bones: impl IntoIterator<Item = (String, Transform)>) -> Self {
        Skeleton { bones: bones.into_iter().map(|(n, t)| (n.to_ascii_lowercase(), t)).collect(), parents: HashMap::new() }
    }

    /// The skeleton with some bones, and what hangs under them, made larger or smaller, as RaceMenu's body scales do it. A bone it hasn't
    /// got is passed over.
    pub fn scaled<'a>(&self, scales: impl IntoIterator<Item = (&'a str, f32)>) -> Self {
        let mut out = self.clone();
        for (bone, factor) in scales {
            let bone = bone.to_ascii_lowercase();
            let Some(middle) = out.bones.get(&bone).map(|b| b.t) else { continue };
            // The parents come from a tree, but a broken file could have two bones of a name: give up after as many steps as there are bones.
            let under = |name: &String| std::iter::successors(Some(name), |n| self.parents.get(*n)).take(self.bones.len()).any(|n| *n == bone);
            for (_, t) in out.bones.iter_mut().filter(|(name, _)| under(name)) {
                t.t = std::array::from_fn(|k| middle[k] + factor * (t.t[k] - middle[k]));
                t.s *= factor;
            }
        }
        out
    }

    /// A bone's transform by name (any case).
    pub fn bone(&self, name: &str) -> Option<&Transform> {
        self.bones.get(&name.to_ascii_lowercase())
    }

    pub fn len(&self) -> usize {
        self.bones.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bones.is_empty()
    }
}

impl Mesh {
    /// Move each vertex by `moves`, in the shape's own space (before any transform), as a face's shapes do
    /// ([`crate::tri`]). `false`, and nothing moves, if there isn't one for each vertex. Normals stay as they are.
    pub fn shift(&mut self, moves: &[[f32; 3]]) -> bool {
        if moves.len() != self.positions.len() {
            return false;
        }
        let world = self.world.unwrap_or(Transform::IDENT);
        let origin = world.point([0.0; 3]);
        for (p, m) in self.positions.iter_mut().zip(moves) {
            let moved = world.point(*m);
            for k in 0..3 {
                p[k] += moved[k] - origin[k];
            }
        }
        for (p, m) in self.skin.iter_mut().flat_map(|s| &mut s.local_positions).zip(moves) {
            for k in 0..3 {
                p[k] += m[k];
            }
        }
        true
    }

    /// The shape as the game poses it on `skeleton`: each vertex goes to the weighted average over
    /// its bones of `bone's transform in the skeleton * the bone's bind transform` applied to the
    /// vertex as stored. A model made on a skeleton that differs from the game's therefore moves
    /// as it does in game; one made on the game's own comes out as it was stored. Bones the
    /// skeleton lacks use the model's own, and a shape with no skin data is returned unchanged.
    pub fn pose(&self, skeleton: &Skeleton) -> Mesh {
        let Some(skin) = &self.skin else { return self.clone() };
        let to_world: Vec<Transform> = skin
            .bones
            .iter()
            .map(|b| skeleton.bone(&b.name).copied().unwrap_or(b.file_world).then(&b.bind))
            .collect();
        let mut out = self.clone();
        for v in 0..skin.local_positions.len() {
            let (mut p, mut n, mut total) = ([0f32; 3], [0f32; 3], 0f32);
            for k in 0..4 {
                let w = skin.weights[v][k];
                if w <= 1e-6 {
                    continue;
                }
                let Some(t) = to_world.get(skin.indices[v][k] as usize) else { continue };
                let moved = t.point(skin.local_positions[v]);
                for c in 0..3 {
                    p[c] += w * moved[c];
                }
                if !skin.local_normals.is_empty() {
                    let r = t.rotate(skin.local_normals[v]);
                    for c in 0..3 {
                        n[c] += w * r[c];
                    }
                }
                total += w;
            }
            if total > 1e-6 {
                out.positions[v] = p.map(|c| c / total);
                if !skin.local_normals.is_empty() {
                    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                    if len > 1e-6 {
                        out.normals[v] = n.map(|c| c / len);
                    }
                }
            }
        }
        out
    }
}

type Mat3 = [[f32; 3]; 3];

fn mat_inverse(m: &Mat3) -> Option<Mat3> {
    let c = |a: usize, b: usize, c: usize, d: usize| m[a / 3][a % 3] * m[b / 3][b % 3] - m[c / 3][c % 3] * m[d / 3][d % 3];
    let (c0, c1, c2) = (c(4, 8, 5, 7), c(5, 6, 3, 8), c(3, 7, 4, 6));
    let det = m[0][0] * c0 + m[0][1] * c1 + m[0][2] * c2;
    if det.abs() < 1e-12 {
        return None;
    }
    let k = 1.0 / det;
    Some([
        [c0 * k, c(2, 7, 1, 8) * k, c(1, 5, 2, 4) * k],
        [c1 * k, c(0, 8, 2, 6) * k, c(2, 3, 0, 5) * k],
        [c2 * k, c(1, 6, 0, 7) * k, c(0, 4, 1, 3) * k],
    ])
}

fn mat_apply(m: &Mat3, v: [f32; 3]) -> [f32; 3] {
    [0, 1, 2].map(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
}

impl Mesh {
    /// The vertices as the file stores them (before any transform) after the shape is changed so that each vertex is drawn `deltas[v]`
    /// further than it is in `positions`. Drawing is what [`Mesh::pose`] makes of the stored vertices when the shape is skinned and a
    /// `skeleton` is given (every vertex goes where the weighted bones take it), and otherwise the stored vertex moved by the shape's
    /// transform. Either is a linear function of the stored vertex, so a change of `d` in what is drawn is the change `A⁻¹ d` in the
    /// stored one, exactly, however far the vertex moved. A vertex whose map cannot be undone (a bone weight that squashes it flat)
    /// is not moved.
    pub fn moved_in_file(&self, skeleton: Option<&Skeleton>, deltas: &[[f32; 3]]) -> Result<Vec<[f32; 3]>> {
        ensure!(deltas.len() == self.positions.len(), "{} changes for {} vertices", deltas.len(), self.positions.len());
        let world = self.world.unwrap_or(Transform::IDENT);
        let world_map: Mat3 = [0, 1, 2].map(|i| [0, 1, 2].map(|j| world.s * world.r[i][j]));
        let stored: Vec<[f32; 3]> = match &self.skin {
            Some(skin) => skin.local_positions.clone(),
            None => self.positions.iter().map(|&p| world.inverse_point(p)).collect(),
        };
        let posed = match (&self.skin, skeleton) {
            (Some(skin), Some(sk)) => Some((
                skin,
                skin.bones.iter().map(|b| sk.bone(&b.name).copied().unwrap_or(b.file_world).then(&b.bind)).collect::<Vec<Transform>>(),
            )),
            _ => None,
        };
        let mut out = Vec::with_capacity(stored.len());
        for (v, (&p, &d)) in stored.iter().zip(deltas).enumerate() {
            let map = match &posed {
                Some((skin, to_world)) => {
                    let (mut a, mut total) = ([[0f32; 3]; 3], 0f32);
                    for k in 0..4 {
                        let w = skin.weights[v][k];
                        let Some(t) = to_world.get(skin.indices[v][k] as usize).filter(|_| w > 1e-6) else { continue };
                        for i in 0..3 {
                            for j in 0..3 {
                                a[i][j] += w * t.s * t.r[i][j];
                            }
                        }
                        total += w;
                    }
                    if total > 1e-6 { a.map(|row| row.map(|c| c / total)) } else { world_map }
                }
                None => world_map,
            };
            let moved = match mat_inverse(&map) {
                Some(inv) => {
                    let e = mat_apply(&inv, d);
                    [p[0] + e[0], p[1] + e[1], p[2] + e[2]]
                }
                None => p,
            };
            out.push(moved);
        }
        Ok(out)
    }

    /// The texture path in `slot` if there is one.
    pub fn texture(&self, slot: usize) -> Option<&str> {
        self.textures.get(slot).map(String::as_str).filter(|s| !s.is_empty())
    }
}

impl Nif {
    /// Smallest box holding every vertex of every mesh, or `None` if there are none.
    pub fn bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        let mut it = self.meshes.iter().flat_map(|m| m.positions.iter());
        let first = *it.next()?;
        Some(it.fold((first, first), |(mut lo, mut hi), p| {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
            (lo, hi)
        }))
    }
}

// ---------------------------------------------------------------- reading

struct Reader<'a> {
    d: &'a [u8],
    p: usize,
}

impl<'a> Reader<'a> {
    fn new(d: &'a [u8]) -> Self {
        Reader { d, p: 0 }
    }
    fn left(&self) -> usize {
        self.d.len() - self.p
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        ensure!(n <= self.left(), "data ends {} bytes early (at {})", n - self.left(), self.p);
        let s = &self.d[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
    fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n).map(|_| ())
    }
    /// `n` items of `size` bytes must fit in what's left.
    fn fits(&self, n: usize, size: usize) -> Result<usize> {
        ensure!(n.checked_mul(size).is_some_and(|t| t <= self.left()), "count {n} doesn't fit in the data");
        Ok(n)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn i32(&mut self) -> Result<i32> {
        Ok(self.u32()? as i32)
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.u32()?))
    }
    fn f32s<const N: usize>(&mut self) -> Result<[f32; N]> {
        let mut o = [0f32; N];
        for v in &mut o {
            *v = self.f32()?;
        }
        Ok(o)
    }
    /// A string with a 32-bit length in front.
    fn sized(&mut self) -> Result<String> {
        let n = self.u32()? as usize;
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
    /// A string with an 8-bit length in front (counting a trailing NUL).
    fn short(&mut self) -> Result<String> {
        let n = self.u8()? as usize;
        Ok(String::from_utf8_lossy(self.take(n)?).trim_end_matches('\0').to_string())
    }
    fn refs(&mut self) -> Result<Vec<i32>> {
        let n = self.u32()? as usize;
        self.fits(n, 4)?;
        (0..n).map(|_| self.i32()).collect()
    }
}

fn half(h: u16) -> f32 {
    let s = if h >> 15 == 1 { -1.0 } else { 1.0 };
    let e = ((h >> 10) & 0x1f) as i32;
    let m = (h & 0x3ff) as f32;
    s * match e {
        0 => m * 2f32.powi(-24),
        31 => if m == 0.0 { f32::INFINITY } else { f32::NAN },
        _ => (1.0 + m / 1024.0) * 2f32.powi(e - 15),
    }
}

// -------------------------------------------------------------- transforms

/// A rotation, translation and uniform scale: `p -> t + s * (r * p)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    pub t: [f32; 3],
    pub r: [[f32; 3]; 3],
    pub s: f32,
}

impl Transform {
    pub const IDENT: Transform = Transform { t: [0.0; 3], r: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], s: 1.0 };

    pub fn is_ident(&self) -> bool {
        self.t == [0.0; 3] && self.r == Self::IDENT.r && self.s == 1.0
    }
    /// Rotate a direction (no translation or scale).
    pub fn rotate(&self, v: [f32; 3]) -> [f32; 3] {
        let mut o = [0f32; 3];
        for (i, row) in self.r.iter().enumerate() {
            o[i] = row[0] * v[0] + row[1] * v[1] + row[2] * v[2];
        }
        o
    }
    /// Move a point.
    pub fn point(&self, v: [f32; 3]) -> [f32; 3] {
        let r = self.rotate(v);
        [self.t[0] + self.s * r[0], self.t[1] + self.s * r[1], self.t[2] + self.s * r[2]]
    }
    /// The point that `point` takes to `p` (the rotation is a proper one, so its inverse is its transpose).
    pub fn inverse_point(&self, p: [f32; 3]) -> [f32; 3] {
        let q = [p[0] - self.t[0], p[1] - self.t[1], p[2] - self.t[2]];
        let s = if self.s.abs() > 1e-12 { self.s } else { 1.0 };
        let mut o = [0f32; 3];
        for (j, v) in o.iter_mut().enumerate() {
            *v = (self.r[0][j] * q[0] + self.r[1][j] * q[1] + self.r[2][j] * q[2]) / s;
        }
        o
    }
    /// `self` is the parent's transform, `c` the child's: the child's, in the parent's parent's space.
    pub fn then(&self, c: &Transform) -> Transform {
        let mut r = [[0f32; 3]; 3];
        for (i, row) in r.iter_mut().enumerate() {
            for (j, v) in row.iter_mut().enumerate() {
                *v = (0..3).map(|k| self.r[i][k] * c.r[k][j]).sum();
            }
        }
        Transform { t: self.point(c.t), r, s: self.s * c.s }
    }
}

// ------------------------------------------------------------------ blocks

struct AvObject {
    name: String,
    flags: u32,
    xf: Transform,
}

fn string_at(strings: &[String], i: i32) -> String {
    usize::try_from(i).ok().and_then(|i| strings.get(i)).cloned().unwrap_or_default()
}

/// The `NiObjectNET` part: name, extra data and controller.
fn object_net(r: &mut Reader, strings: &[String]) -> Result<String> {
    let name = string_at(strings, r.i32()?);
    r.refs()?; // extra data
    r.i32()?; // controller
    Ok(name)
}

/// `NiAVObject`: `NiObjectNET`, flags, transform and collision.
fn av_object(r: &mut Reader, strings: &[String]) -> Result<AvObject> {
    let name = object_net(r, strings)?;
    let flags = r.u32()?;
    let t = r.f32s::<3>()?;
    let mut rot = [[0f32; 3]; 3];
    for row in &mut rot {
        *row = r.f32s::<3>()?;
    }
    let s = r.f32()?;
    r.i32()?; // collision object
    Ok(AvObject { name, flags, xf: Transform { t, r: rot, s } })
}

#[derive(Default, Clone)]
struct Geometry {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    colors: Vec<[u8; 4]>,
    triangles: Vec<[u16; 3]>,
    /// Skinned vertices: four bone weights and four bone indices each (indices into the skin
    /// instance's bone list, checked against the skin data on real models: 100% of 48,317 vertices).
    skin_weights: Vec<[f32; 4]>,
    skin_bones: Vec<[u8; 4]>,
    /// How many vertices the buffer held, whether or not they had positions.
    vertices: usize,
    /// An LE skin partition: it holds only the skin (weights and bones), the geometry is in the shape's data.
    skin_only: bool,
    /// Where an SE vertex buffer with positions is in its block, for [`replace_positions`].
    loc: Option<VertexLoc>,
    /// Where an SE shape's own triangle list is in its block, for [`remove_triangles`].
    tri_loc: Option<TriLoc>,
    /// Where each skin partition's triangles are in its block, for [`remove_triangles`].
    parts: Vec<PartLoc>,
}

/// A `BSTriShape`'s triangles in its block: where the count (16 bits) is, where the data size (32 bits) is, where the list starts.
#[derive(Debug, Clone, Copy)]
struct TriLoc {
    count_at: usize,
    size_at: usize,
    tris_at: usize,
    count: usize,
}

/// One skin partition's triangles in its block: where the count (16 bits) is, and where the local list (indices into the partition's
/// vertex map) and the copy (indices into the shape's buffer) start. `local_at` is `None` for a partition made of strips or with no list.
#[derive(Debug, Clone, Copy)]
struct PartLoc {
    count_at: usize,
    count: usize,
    strips: bool,
    local_at: Option<usize>,
    copy_at: usize,
}

/// An SE vertex buffer in a block: where it starts (from the block's start), the size of one vertex, how many there are and where
/// the position (three floats) is within a vertex.
#[derive(Debug, Clone, Copy)]
struct VertexLoc {
    offset: usize,
    size: usize,
    count: usize,
    position: usize,
}

impl VertexLoc {
    /// For a buffer taken at `offset` and described by `desc`; `None` if the vertices have no positions.
    fn new(offset: usize, desc: u64, count: usize) -> Option<VertexLoc> {
        let has_position = (desc >> 44) & 0x1 != 0;
        has_position.then(|| VertexLoc { offset, size: ((desc & 0xF) * 4) as usize, count, position: (((desc >> 4) & 0xF) * 4) as usize })
    }
}

/// Decode a packed SE vertex buffer described by `desc` (see `BSVertexDesc`).
fn decode_vertices(raw: &[u8], desc: u64, n: usize, g: &mut Geometry) -> Result<()> {
    const VF_VERTEX: u64 = 0x1;
    const VF_UV: u64 = 0x2;
    const VF_UV2: u64 = 0x4;
    const VF_NORMAL: u64 = 0x8;
    const VF_TANGENT: u64 = 0x10;
    const VF_COLORS: u64 = 0x20;
    const VF_SKINNED: u64 = 0x40;
    const VF_LANDDATA: u64 = 0x80;
    const VF_EYEDATA: u64 = 0x100;

    let size = ((desc & 0xF) * 4) as usize;
    let flags = (desc >> 44) & 0x3FF;
    let has = |f: u64| flags & f != 0;
    let off = |shift: u32| (((desc >> shift) & 0xF) * 4) as usize;
    // Sizes of what SE stores per vertex: float position plus a float, half UVs, byte normals...
    let expected: usize = [
        (VF_VERTEX, 16),
        (VF_UV, 4),
        (VF_UV2, 4),
        (VF_NORMAL, 4),
        (VF_TANGENT, 4),
        (VF_COLORS, 4),
        (VF_SKINNED, 12),
        (VF_LANDDATA, 4),
        (VF_EYEDATA, 4),
    ]
    .iter()
    .filter(|(f, _)| has(*f))
    .map(|(_, s)| s)
    .sum();
    ensure!(size == expected, "vertex size {size} doesn't match the format's {expected} (flags {flags:#x})");
    ensure!(n.checked_mul(size).is_some_and(|t| t <= raw.len()), "vertex data is cut off");
    let (o_pos, o_uv, o_normal, o_color, o_skin) = (off(4), off(8), off(16), off(24), off(28));
    // Every attribute we read must lie inside the vertex, whatever the descriptor says.
    for (flag, offset, len) in [(VF_VERTEX, o_pos, 12), (VF_UV, o_uv, 4), (VF_NORMAL, o_normal, 3), (VF_COLORS, o_color, 4), (VF_SKINNED, o_skin, 12)] {
        ensure!(!has(flag) || offset + len <= size, "vertex attribute at {offset} doesn't fit a {size}-byte vertex");
    }
    g.vertices = n;
    for v in raw.chunks_exact(size).take(n) {
        let f = |o: usize| f32::from_le_bytes(v[o..o + 4].try_into().unwrap());
        // A `BSDynamicTriShape` keeps its positions apart from the rest of its vertices.
        if has(VF_VERTEX) {
            g.positions.push([f(o_pos), f(o_pos + 4), f(o_pos + 8)]);
        }
        if has(VF_UV) {
            let h = |o: usize| half(u16::from_le_bytes(v[o..o + 2].try_into().unwrap()));
            g.uvs.push([h(o_uv), h(o_uv + 2)]);
        }
        if has(VF_NORMAL) {
            let b = |o: usize| v[o] as f32 / 127.5 - 1.0;
            g.normals.push([b(o_normal), b(o_normal + 1), b(o_normal + 2)]);
        }
        if has(VF_COLORS) {
            g.colors.push(v[o_color..o_color + 4].try_into().unwrap());
        }
        if has(VF_SKINNED) {
            let h = |k: usize| half(u16::from_le_bytes(v[o_skin + 2 * k..o_skin + 2 * k + 2].try_into().unwrap()));
            g.skin_weights.push([h(0), h(1), h(2), h(3)]);
            g.skin_bones.push(v[o_skin + 8..o_skin + 12].try_into().unwrap());
        }
    }
    Ok(())
}

struct Shape {
    av: AvObject,
    skin: i32,
    shader: i32,
    alpha: i32,
    data: i32, // NiTriShapeData ref for old-style shapes
    own: Option<Geometry>,
    /// A `BSDynamicTriShape`'s positions, for when its vertex data has none.
    dynamic: Vec<[f32; 3]>,
    /// Where those are in the block.
    dynamic_at: usize,
    /// Where the bounding sphere is in the block (a `BSTriShape`; unused for an `NiTriShape`).
    bound_at: usize,
}

fn bs_tri_shape(r: &mut Reader, strings: &[String]) -> Result<Shape> {
    let av = av_object(r, strings)?;
    let bound_at = r.p;
    r.skip(16)?; // bounding sphere
    let (skin, shader, alpha) = (r.i32()?, r.i32()?, r.i32()?);
    let desc = r.u64()?;
    let count_at = r.p;
    let ntris = r.u16()? as usize;
    let nverts = r.u16()? as usize;
    let data_size = r.u32()? as usize;
    let mut own = None;
    if data_size > 0 {
        // The data size covers the vertices and then the triangles.
        let size = ((desc & 0xF) * 4) as usize;
        ensure!(
            nverts * size + ntris * 6 == data_size,
            "data is {data_size} bytes, expected {nverts} vertices x {size} + {ntris} triangles x 6"
        );
        let mut g = Geometry::default();
        let at = r.p;
        decode_vertices(r.take(nverts * size)?, desc, nverts, &mut g)?;
        g.loc = VertexLoc::new(at, desc, nverts);
        g.tri_loc = Some(TriLoc { count_at, size_at: count_at + 4, tris_at: r.p, count: ntris });
        for _ in 0..ntris {
            g.triangles.push([r.u16()?, r.u16()?, r.u16()?]);
        }
        own = Some(g);
    }
    Ok(Shape { av, skin, shader, alpha, data: -1, own, dynamic: Vec::new(), dynamic_at: 0, bound_at })
}

/// `BSDynamicTriShape` (faces and hair): a `BSTriShape`, then its positions again as 16-byte
/// vectors (the fourth number is for the game's morphing). A skinned one has no positions in its
/// vertex data at all, so these are the only ones.
fn bs_dynamic_tri_shape(r: &mut Reader, strings: &[String]) -> Result<Shape> {
    let mut shape = bs_tri_shape(r, strings)?;
    ensure!(r.u32()? == 0, "particle data isn't supported");
    let size = r.u32()? as usize;
    ensure!(size.is_multiple_of(16), "dynamic data of {size} bytes isn't whole vectors");
    shape.dynamic_at = r.p;
    for v in r.take(size)?.chunks_exact(16) {
        let f = |o: usize| f32::from_le_bytes(v[o..o + 4].try_into().unwrap());
        shape.dynamic.push([f(0), f(4), f(8)]);
    }
    Ok(shape)
}

/// `NiTriShape` and friends: geometry is in a separate `NiTriShapeData`.
fn ni_tri_shape(r: &mut Reader, strings: &[String]) -> Result<Shape> {
    let av = av_object(r, strings)?;
    let data = r.i32()?;
    let skin = r.i32()?;
    let materials = r.u32()? as usize;
    r.fits(materials, 8)?;
    r.skip(materials * 8)?; // material names and extra data
    r.skip(4 + 1)?; // active material, needs-update flag
    let (shader, alpha) = (r.i32()?, r.i32()?);
    Ok(Shape { av, skin, shader, alpha, data, own: None, dynamic: Vec::new(), dynamic_at: 0, bound_at: usize::MAX })
}

fn ni_tri_shape_data(r: &mut Reader) -> Result<Geometry> {
    r.skip(4)?; // group id
    let n = r.u16()? as usize;
    r.skip(2)?; // keep and compress flags
    let mut g = Geometry::default();
    if r.u8()? != 0 {
        r.fits(n, 12)?;
        for _ in 0..n {
            g.positions.push(r.f32s::<3>()?);
        }
    }
    let bs_flags = r.u16()?;
    r.skip(4)?; // material CRC
    if r.u8()? != 0 {
        r.fits(n, 12)?;
        for _ in 0..n {
            g.normals.push(r.f32s::<3>()?);
        }
        if bs_flags & 0x1000 != 0 {
            r.skip(n.checked_mul(24).context("count overflow")?)?; // tangents and bitangents
        }
    }
    r.skip(16)?; // bounding sphere
    if r.u8()? != 0 {
        r.fits(n, 16)?;
        for _ in 0..n {
            let c = r.f32s::<4>()?;
            g.colors.push(c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8));
        }
    }
    if bs_flags & 1 != 0 {
        r.fits(n, 8)?;
        for _ in 0..n {
            g.uvs.push(r.f32s::<2>()?);
        }
    }
    r.skip(2 + 4)?; // consistency flags, additional data
    let ntris = r.u16()? as usize;
    r.skip(4)?; // number of triangle points
    if r.u8()? != 0 {
        r.fits(ntris, 6)?;
        for _ in 0..ntris {
            g.triangles.push([r.u16()?, r.u16()?, r.u16()?]);
        }
    }
    Ok(g)
}

/// Geometry of a skinned shape, from `NiSkinPartition`; must use the whole block.
/// An `NiTransform` as `NiSkinData` stores it: rotation, then translation, then scale.
fn ni_transform(r: &mut Reader) -> Result<Transform> {
    let mut rot = [[0f32; 3]; 3];
    for row in &mut rot {
        *row = r.f32s::<3>()?;
    }
    let t = r.f32s::<3>()?;
    Ok(Transform { t, r: rot, s: r.f32()? })
}

/// The bind transform of each bone in an `NiSkinData`; the per-bone weight lists it also holds
/// are skipped (the vertex data has the weights).
fn skin_data(r: &mut Reader) -> Result<Vec<Transform>> {
    ni_transform(r)?; // the skin's own transform
    let n = r.u32()? as usize;
    let has_weights = r.u8()? != 0;
    r.fits(n, 52 + 16 + 2)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(ni_transform(r)?);
        r.skip(16)?; // bounding sphere
        let verts = r.u16()? as usize;
        if has_weights {
            r.skip(verts * 6)?;
        }
    }
    Ok(out)
}

fn skin_partition(r: &mut Reader) -> Result<Geometry> {
    let parts = r.u32()? as usize;
    let data_size = r.u32()? as usize;
    let vertex_size = r.u32()? as usize;
    let desc = r.u64()?;
    let mut g = Geometry::default();
    if data_size > 0 {
        ensure!(data_size.checked_rem(vertex_size) == Some(0), "vertex buffer size doesn't divide by the vertex size");
        let at = r.p;
        let raw = r.take(data_size)?;
        // Face and hair meshes (`BSDynamicTriShape`) keep positions in the shape itself, so their
        // partition's vertices have none (see `bs_dynamic_tri_shape`).
        decode_vertices(raw, desc, data_size / vertex_size, &mut g)?;
        g.loc = VertexLoc::new(at, desc, data_size / vertex_size);
    }
    r.fits(parts, 20)?;
    for _ in 0..parts {
        let count_at = r.p + 2;
        let nv = r.u16()? as usize;
        let nt = r.u16()? as usize;
        let nb = r.u16()? as usize;
        let ns = r.u16()? as usize;
        let nw = r.u16()? as usize;
        r.skip(nb * 2)?; // bones
        if r.u8()? != 0 {
            r.skip(nv * 2)?; // vertex map
        }
        if r.u8()? != 0 {
            r.skip(nv * nw * 4)?; // weights
        }
        r.fits(ns, 2)?;
        let strips: usize = (0..ns).map(|_| r.u16().map(|v| v as usize)).sum::<Result<_>>()?;
        let mut local_at = None;
        if r.u8()? != 0 {
            local_at = (ns == 0).then_some(r.p);
            r.skip(if ns > 0 { strips * 2 } else { nt * 6 })?; // local triangles or strips
        }
        if r.u8()? != 0 {
            r.skip(nv * nw)?; // bone indices
        }
        r.skip(1 + 1 + 8)?; // LOD level, global vertex buffer flag, vertex desc
        r.fits(nt, 6)?;
        g.parts.push(PartLoc { count_at, count: nt, strips: ns > 0, local_at, copy_at: r.p });
        for _ in 0..nt {
            g.triangles.push([r.u16()?, r.u16()?, r.u16()?]); // "triangles copy": indices into the shared buffer
        }
    }
    ensure!(r.left() == 0, "{} bytes left over", r.left());
    Ok(g)
}

/// An LE (stream 83) `NiSkinPartition`: per partition its bones, the vertex map, and per vertex four weights
/// and four bone indices (local to the partition). There are no positions here; they are in the shape's
/// `NiTriShapeData`. The result is per shape vertex: weights, and bone indices turned into indices of the
/// skin instance's bone list, as the SE buffer has them.
fn skin_partition_le(r: &mut Reader) -> Result<Geometry> {
    let parts = r.u32()? as usize;
    r.fits(parts, 12)?;
    let mut g = Geometry { skin_only: true, ..Geometry::default() };
    for _ in 0..parts {
        let nv = r.u16()? as usize;
        let nt = r.u16()? as usize;
        let nb = r.u16()? as usize;
        let ns = r.u16()? as usize;
        let nw = r.u16()? as usize;
        r.fits(nb, 2)?;
        let bones: Vec<u16> = (0..nb).map(|_| r.u16()).collect::<Result<_>>()?;
        let vertex_map: Option<Vec<usize>> = if r.u8()? != 0 {
            r.fits(nv, 2)?;
            Some((0..nv).map(|_| r.u16().map(|v| v as usize)).collect::<Result<_>>()?)
        } else {
            None
        };
        let weights: Option<Vec<f32>> = if r.u8()? != 0 {
            r.fits(nv.checked_mul(nw).context("count overflow")?, 4)?;
            Some((0..nv * nw).map(|_| r.f32()).collect::<Result<_>>()?)
        } else {
            None
        };
        r.fits(ns, 2)?;
        let strips: usize = (0..ns).map(|_| r.u16().map(|v| v as usize)).sum::<Result<_>>()?;
        if r.u8()? != 0 {
            r.skip(if ns > 0 { strips * 2 } else { nt * 6 })?; // this partition's triangles or strips
        }
        let indices: Option<Vec<u8>> = if r.u8()? != 0 {
            r.fits(nv.checked_mul(nw).context("count overflow")?, 1)?;
            Some(r.take(nv * nw)?.to_vec())
        } else {
            None
        };
        r.skip(2)?; // LOD level and a flag
        let (Some(weights), Some(indices)) = (weights, indices) else { continue };
        ensure!(nw > 0 && nw <= 4, "{nw} weights per vertex");
        for k in 0..nv {
            let at = vertex_map.as_ref().map_or(k, |m| m[k]);
            ensure!(at < 65536, "vertex map entry out of range");
            if g.skin_weights.len() <= at {
                g.skin_weights.resize(at + 1, [0.0; 4]);
                g.skin_bones.resize(at + 1, [0; 4]);
            }
            let mut w = [0.0f32; 4];
            let mut b = [0u8; 4];
            for j in 0..nw {
                w[j] = weights[k * nw + j];
                let local = indices[k * nw + j] as usize;
                b[j] = u8::try_from(*bones.get(local).context("bone index outside the partition's bones")?).context("bone index above 255")?;
            }
            g.skin_weights[at] = w;
            g.skin_bones[at] = b;
        }
    }
    ensure!(r.left() == 0, "{} bytes left over", r.left());
    Ok(g)
}

struct Node {
    av: AvObject,
    children: Vec<i32>,
    /// Where the first child's number is in the block (after the count), for [`remove_triangles`] to detach a shape.
    children_at: usize,
    /// For a switch node: the child that's shown.
    switch: Option<u32>,
}

fn node(r: &mut Reader, strings: &[String], switch: bool) -> Result<Node> {
    let av = av_object(r, strings)?;
    let children_at = r.p + 4;
    let children = r.refs()?;
    r.refs()?; // effects
    let switch = if switch {
        r.u16()?;
        Some(r.u32()?)
    } else {
        None
    };
    Ok(Node { av, children, children_at, switch })
}

enum Block {
    Node(Node),
    Shape(Shape),
    TriData(Geometry),
    SkinInstance { data: i32, partition: i32, bones: Vec<i32>, parts: Vec<u16> },
    /// Each bone's bind transform: from the skin's space to the bone's.
    SkinData(Vec<Transform>),
    SkinPartition(Geometry),
    Lighting { shader_type: u32, flags1: u32, flags2: u32, texture_set: i32, specular: Option<Specular> },
    Effect { flags2: u32, texture: String },
    TextureSet(Vec<String>),
    Alpha(Alpha),
}

fn parse_block(ty: &str, data: &[u8], strings: &[String], le: bool) -> Result<Option<Block>> {
    let mut r = Reader::new(data);
    let r = &mut r;
    Ok(Some(match ty {
        "NiNode" | "BSFadeNode" | "BSLeafAnimNode" | "BSTreeNode" | "BSMultiBoundNode" | "BSOrderedNode" | "BSValueNode"
        | "BSBlastNode" | "BSDamageStage" | "BSDebrisNode" | "NiBillboardNode" => Block::Node(node(r, strings, false)?),
        "NiSwitchNode" => Block::Node(node(r, strings, true)?),
        "BSTriShape" | "BSSubIndexTriShape" | "BSMeshLODTriShape" => Block::Shape(bs_tri_shape(r, strings)?),
        "BSDynamicTriShape" => Block::Shape(bs_dynamic_tri_shape(r, strings)?),
        "NiTriShape" => Block::Shape(ni_tri_shape(r, strings)?),
        "NiTriShapeData" => Block::TriData(ni_tri_shape_data(r)?),
        "NiSkinInstance" | "BSDismemberSkinInstance" => {
            let data = r.i32()?; // NiSkinData
            let partition = r.i32()?;
            r.i32()?; // skeleton root
            let bones = r.refs()?;
            let mut parts = Vec::new();
            if ty == "BSDismemberSkinInstance" {
                let n = r.u32()? as usize;
                r.fits(n, 4)?;
                for _ in 0..n {
                    r.u16()?; // partition flags
                    parts.push(r.u16()?);
                }
            }
            Block::SkinInstance { data, partition, bones, parts }
        }
        "NiSkinData" => Block::SkinData(skin_data(r)?),
        "NiSkinPartition" => Block::SkinPartition(if le { skin_partition_le(r)? } else { skin_partition(r)? }),
        "BSLightingShaderProperty" => {
            let shader_type = r.u32()?;
            object_net(r, strings)?;
            let flags1 = r.u32()?;
            let flags2 = r.u32()?;
            r.skip(16)?; // UV offset and scale
            let texture_set = r.i32()?;
            // Emissive colour (3 floats), emissive multiple, clamp mode, alpha and refraction (28 bytes),
            // then glossiness, specular colour and specular strength. Checked on vanilla armour:
            // glossiness 80, colour (1, 1, 1), strength 1. A block too short to hold it (some tools write
            // less) just has none.
            let specular = (|| -> Result<Option<Specular>> {
                r.skip(28)?;
                let glossiness = r.f32()?;
                let color = [r.f32()?, r.f32()?, r.f32()?];
                let strength = r.f32()?;
                // Only the default shader (type 0) has the shine drawn here: its strength is the normal
                // map's alpha. Skin, hair and the rest take it from other maps (skin has model-space
                // normals and a specular map of its own, and a specular colour like (1, 1, 3) on purpose).
                let color = color.map(|c| c.clamp(0.0, 1.0));
                Ok((flags1 & 1 != 0 && shader_type == 0).then_some(Specular { color, strength, glossiness }))
            })()
            .unwrap_or(None);
            Block::Lighting { shader_type, flags1, flags2, texture_set, specular }
        }
        "BSEffectShaderProperty" => {
            object_net(r, strings)?;
            r.u32()?;
            let flags2 = r.u32()?;
            r.skip(16)?;
            Block::Effect { flags2, texture: r.sized()? }
        }
        "BSShaderTextureSet" => {
            let n = r.u32()? as usize;
            r.fits(n, 4)?;
            Block::TextureSet((0..n).map(|_| r.sized()).collect::<Result<_>>()?)
        }
        "NiAlphaProperty" => {
            object_net(r, strings)?;
            let flags = r.u16()?;
            Block::Alpha(Alpha { blend: flags & 1 != 0, test: flags & 0x200 != 0, threshold: r.u8()? })
        }
        _ => return Ok(None),
    }))
}

/// Block types that name geometry or hierarchy but that this reader doesn't handle.
fn looks_visible(ty: &str) -> bool {
    !ty.starts_with("bhk")
        && (ty.ends_with("TriShape") || ty.ends_with("TriStrips") || ty.ends_with("Node") || ty.contains("Particle") || ty.ends_with("Geometry"))
}

// -------------------------------------------------------------------- file

/// Parse a Skyrim SE model. Fails for files that aren't one, and with
/// [`LegacyFormat`] (see [`anyhow::Error::downcast_ref`]) for Skyrim LE
/// models; problems inside single blocks become [`Nif::warnings`].
pub fn parse(bytes: &[u8]) -> Result<Nif> {
    parse_blocks(bytes).map(|(nif, ..)| nif)
}

/// [`parse`], and also the blocks it was made of with where each starts in the file.
fn parse_blocks(bytes: &[u8]) -> Result<(Nif, Vec<Option<Block>>, Vec<usize>)> {
    let nl = bytes.iter().take(128).position(|&c| c == b'\n').context("no Gamebryo header line")?;
    ensure!(bytes.starts_with(b"Gamebryo File Format") || bytes.starts_with(b"NetImmerse File Format"), "not a NIF file");
    let mut r = Reader::new(bytes);
    r.p = nl + 1;
    let version = r.u32()?;
    ensure!(version == VERSION_SSE, "NIF version {version:#x} isn't 20.2.0.7");
    ensure!(r.u8()? == 1, "big-endian NIFs aren't supported");
    let user_version = r.u32()?;
    let block_count = r.u32()? as usize;
    if user_version < 3 {
        return Err(LegacyFormat { bs_version: 0 }.into());
    }
    let bs_version = r.u32()?;
    if bs_version != BS_SSE && bs_version != BS_LE {
        return Err(LegacyFormat { bs_version }.into());
    }
    r.short()?; // author
    r.short()?; // process script
    r.short()?; // export script

    let type_count = r.u16()? as usize;
    r.fits(type_count, 4)?;
    let types: Vec<String> = (0..type_count).map(|_| r.sized()).collect::<Result<_>>()?;
    // Per block: a type index (2 bytes) and a size (4 bytes).
    r.fits(block_count, 6)?;
    let type_of: Vec<usize> = (0..block_count).map(|_| r.u16().map(|v| (v & 0x7fff) as usize)).collect::<Result<_>>()?;
    let sizes: Vec<usize> = (0..block_count).map(|_| r.u32().map(|v| v as usize)).collect::<Result<_>>()?;
    let string_count = r.u32()? as usize;
    r.u32()?; // longest string
    r.fits(string_count, 4)?;
    let strings: Vec<String> = (0..string_count).map(|_| r.sized()).collect::<Result<_>>()?;
    let group_count = r.u32()? as usize;
    r.fits(group_count, 4)?;
    r.skip(group_count * 4)?;
    ensure!(
        sizes.iter().try_fold(0usize, |a, &s| a.checked_add(s)).is_some_and(|t| t <= r.left()),
        "blocks are larger than the file"
    );

    let mut nif = Nif::default();
    let mut blocks: Vec<Option<Block>> = Vec::with_capacity(block_count);
    let mut starts: Vec<usize> = Vec::with_capacity(block_count);
    let mut unsupported = HashSet::new();
    for i in 0..block_count {
        let ty = types.get(type_of[i]).map(String::as_str).context("block has an unknown type index")?;
        starts.push(r.p);
        let data = r.take(sizes[i])?;
        match parse_block(ty, data, &strings, bs_version == BS_LE) {
            Ok(b) => {
                if b.is_none() && looks_visible(ty) {
                    unsupported.insert(ty.to_string());
                }
                blocks.push(b);
            }
            Err(e) => {
                nif.warnings.push(format!("block {i} ({ty}): {e:#}"));
                blocks.push(None);
            }
        }
    }
    nif.unsupported = unsupported.into_iter().collect();
    nif.unsupported.sort();
    assemble(&blocks, &mut nif);
    Ok((nif, blocks, starts))
}

/// A copy of the NIF `bytes` in which the shapes named in `edits` have the positions given (in the shape's own space, as the file
/// stores them: see [`Mesh::moved_in_file`]) and a bounding sphere to fit them; every other byte is as it was. An SE shape with its
/// vertices in the shape or in its skin partition can be written; anything else (an LE shape, a face or hair `BSDynamicTriShape`)
/// is an error and nothing is returned.
pub fn replace_positions(bytes: &[u8], edits: &[(&str, &[[f32; 3]])]) -> Result<Vec<u8>> {
    let (_, blocks, starts) = parse_blocks(bytes)?;
    let mut out = bytes.to_vec();
    for (name, positions) in edits {
        let (index, shape) = blocks
            .iter()
            .enumerate()
            .find_map(|(i, b)| match b {
                Some(Block::Shape(s)) if s.av.name == *name => Some((i, s)),
                _ => None,
            })
            .with_context(|| format!("the file has no shape named '{name}'"))?;
        ensure!(shape.dynamic.is_empty(), "'{name}' keeps its positions apart from its vertices (hair or face): not supported");
        // The buffer: in the shape, or (a skinned SE shape) in its skin partition.
        let (block, loc) = match shape.own.as_ref().and_then(|g| g.loc) {
            Some(loc) => (index, loc),
            None => {
                let partition = match usize::try_from(shape.skin).ok().and_then(|i| blocks.get(i)) {
                    Some(Some(Block::SkinInstance { partition, .. })) => usize::try_from(*partition).ok(),
                    _ => None,
                };
                let found = partition.and_then(|p| match blocks.get(p) {
                    Some(Some(Block::SkinPartition(g))) => g.loc.map(|loc| (p, loc)),
                    _ => None,
                });
                found.with_context(|| format!("'{name}' has no SE vertex buffer with positions to write"))?
            }
        };
        ensure!(positions.len() == loc.count, "'{name}' has {} vertices, {} positions given", loc.count, positions.len());
        for (v, p) in positions.iter().enumerate() {
            let at = starts[block] + loc.offset + v * loc.size + loc.position;
            for (k, c) in p.iter().enumerate() {
                out[at + 4 * k..at + 4 * k + 4].copy_from_slice(&c.to_le_bytes());
            }
        }
        // The bounding sphere (centre and radius, in the shape's space) follows the vertices.
        if shape.bound_at != usize::MAX {
            let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
            for p in positions.iter() {
                for k in 0..3 {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
            }
            let centre = [0, 1, 2].map(|k| (lo[k] + hi[k]) / 2.0);
            let radius = positions.iter().map(|p| ((p[0] - centre[0]).powi(2) + (p[1] - centre[1]).powi(2) + (p[2] - centre[2]).powi(2)).sqrt()).fold(0f32, f32::max);
            let at = starts[index] + shape.bound_at;
            for (k, c) in centre.iter().chain(std::iter::once(&radius)).enumerate() {
                out[at + 4 * k..at + 4 * k + 4].copy_from_slice(&c.to_le_bytes());
            }
        }
    }
    Ok(out)
}

/// A copy of the NIF `bytes` in which each vertex of the face or hair shapes (`BSDynamicTriShape`) named in `edits` is moved by as much as
/// given, in the shape's own space; every other byte is as it was (the bounding sphere too: a face is moved by little).
pub fn shift_dynamic(bytes: &[u8], edits: &[(&str, Vec<[f32; 3]>)]) -> Result<Vec<u8>> {
    let (_, blocks, starts) = parse_blocks(bytes)?;
    let mut out = bytes.to_vec();
    for (name, moves) in edits {
        let (index, shape) = blocks
            .iter()
            .enumerate()
            .find_map(|(i, b)| match b {
                Some(Block::Shape(s)) if s.av.name == *name => Some((i, s)),
                _ => None,
            })
            .with_context(|| format!("the file has no shape named '{name}'"))?;
        ensure!(!shape.dynamic.is_empty(), "'{name}' is not a face or hair shape");
        ensure!(shape.dynamic.len() == moves.len(), "'{name}' has {} vertices, {} moves given", shape.dynamic.len(), moves.len());
        for (v, (p, m)) in shape.dynamic.iter().zip(moves).enumerate() {
            for k in 0..3 {
                let at = starts[index] + shape.dynamic_at + 16 * v + 4 * k;
                out[at..at + 4].copy_from_slice(&(p[k] + m[k]).to_le_bytes());
            }
        }
    }
    Ok(out)
}

/// Something done to the bytes of one block: `len` bytes at `at` (from the block's start) become `with`.
struct Splice {
    at: usize,
    len: usize,
    with: Vec<u8>,
}

/// Take shape block `index` out of the model by making its place in its parent's list of children empty (-1). The block stays in the file,
/// where nothing points at it: the game never reaches it, and a merge (which keeps only what the root reaches) leaves it out.
fn detach(blocks: &[Option<Block>], index: usize, name: &str, splices: &mut HashMap<usize, Vec<Splice>>) -> Result<()> {
    let (parent, node, at) = blocks
        .iter()
        .enumerate()
        .find_map(|(p, b)| match b {
            Some(Block::Node(n)) => n.children.iter().position(|&c| c >= 0 && c as usize == index).map(|k| (p, n, k)),
            _ => None,
        })
        .with_context(|| format!("'{name}' hangs under no node, so it can't be taken out"))?;
    splices.entry(parent).or_default().push(Splice { at: node.children_at + 4 * at, len: 4, with: (-1i32).to_le_bytes().to_vec() });
    Ok(())
}

/// A copy of the NIF `bytes` in which the triangles of the shapes named in `edits` are gone: for each shape, the numbers of the triangles
/// as [`Mesh::triangles`] lists them. The vertices stay where they are (some may be left that no triangle uses), so a vertex number, a
/// weight or an offset keeps its meaning. A shape's own triangle list (a `BSTriShape`) or its skin partitions' (each partition's local list
/// and its copy) are cut, and the counts, the block sizes and the sizes in the header follow. A shape made of strips, an LE shape and a
/// shape whose skin partition another shape shares are errors, and nothing is returned. A shape with all its triangles cut is taken out of the model
/// (see `detach`).
pub fn remove_triangles(bytes: &[u8], edits: &[(&str, &[usize])]) -> Result<Vec<u8>> {
    let (_, blocks, starts) = parse_blocks(bytes)?;
    let mut splices: HashMap<usize, Vec<Splice>> = HashMap::new();
    let cut = |m: &mut HashMap<usize, Vec<Splice>>, block: usize, at: usize, len: usize, with: Vec<u8>| m.entry(block).or_default().push(Splice { at, len, with });
    for (name, gone) in edits {
        let (index, shape) = blocks
            .iter()
            .enumerate()
            .find_map(|(i, b)| match b {
                Some(Block::Shape(s)) if s.av.name == *name => Some((i, s)),
                _ => None,
            })
            .with_context(|| format!("the file has no shape named '{name}'"))?;
        let same = blocks.iter().filter(|b| matches!(b, Some(Block::Shape(s)) if s.av.name == *name)).count();
        ensure!(same == 1, "{same} shapes are named '{name}': which one is meant can't be told");
        let mut gone: Vec<usize> = gone.to_vec();
        gone.sort_unstable();
        gone.dedup();
        if gone.is_empty() {
            continue;
        }
        if let Some(t) = shape.own.as_ref().and_then(|g| g.tri_loc) {
            ensure!(*gone.last().unwrap() < t.count, "'{name}' has {} triangles, not {}", t.count, gone.last().unwrap() + 1);
            if gone.len() == t.count {
                detach(&blocks, index, name, &mut splices)?;
                continue;
            }
            let left = (t.count - gone.len()) as u16;
            let size = u32::from_le_bytes(bytes[starts[index] + t.size_at..][..4].try_into()?) - 6 * gone.len() as u32;
            cut(&mut splices, index, t.count_at, 2, left.to_le_bytes().to_vec());
            cut(&mut splices, index, t.size_at, 4, size.to_le_bytes().to_vec());
            for &k in &gone {
                cut(&mut splices, index, t.tris_at + 6 * k, 6, vec![]);
            }
            continue;
        }
        let partition = match usize::try_from(shape.skin).ok().and_then(|i| blocks.get(i)) {
            Some(Some(Block::SkinInstance { partition, .. })) => usize::try_from(*partition).ok(),
            _ => None,
        };
        let Some((pblock, g)) = partition.and_then(|p| match blocks.get(p) {
            Some(Some(Block::SkinPartition(g))) if !g.skin_only && !g.parts.is_empty() => Some((p, g)),
            _ => None,
        }) else {
            bail!("'{name}' has no SE triangle list to cut");
        };
        let sharing = blocks
            .iter()
            .filter(|b| match b {
                Some(Block::Shape(o)) => matches!(usize::try_from(o.skin).ok().and_then(|i| blocks.get(i)), Some(Some(Block::SkinInstance { partition, .. })) if usize::try_from(*partition).ok() == Some(pblock)),
                _ => false,
            })
            .count();
        ensure!(sharing == 1, "'{name}' shares its skin partition with {} other shapes: cutting it would cut them too", sharing - 1);
        let total: usize = g.parts.iter().map(|p| p.count).sum();
        ensure!(*gone.last().unwrap() < total, "'{name}' has {total} triangles, not {}", gone.last().unwrap() + 1);
        if gone.len() == total {
            detach(&blocks, index, name, &mut splices)?;
            continue;
        }
        let mut first = 0;
        for p in &g.parts {
            let here: Vec<usize> = gone.iter().filter(|&&k| k >= first && k < first + p.count).map(|k| k - first).collect();
            first += p.count;
            if here.is_empty() {
                continue;
            }
            ensure!(!p.strips, "'{name}' is made of triangle strips: not supported");
            cut(&mut splices, pblock, p.count_at, 2, ((p.count - here.len()) as u16).to_le_bytes().to_vec());
            for &k in &here {
                if let Some(l) = p.local_at {
                    cut(&mut splices, pblock, l + 6 * k, 6, vec![]);
                }
                cut(&mut splices, pblock, p.copy_at + 6 * k, 6, vec![]);
            }
        }
    }
    rebuild(bytes, &starts, splices)
}

/// `bytes` with the changes of `splices` (block number -> what to do) made, the block sizes in the header following.
fn rebuild(bytes: &[u8], starts: &[usize], mut splices: HashMap<usize, Vec<Splice>>) -> Result<Vec<u8>> {
    // The header: where the block sizes are.
    let nl = bytes.iter().take(128).position(|&c| c == b'\n').context("no Gamebryo header line")?;
    let mut r = Reader::new(bytes);
    r.p = nl + 1;
    r.skip(4 + 1 + 4)?;
    let count = r.u32()? as usize;
    r.skip(4)?;
    r.short()?;
    r.short()?;
    r.short()?;
    let types = r.u16()? as usize;
    for _ in 0..types {
        r.sized()?;
    }
    r.skip(count * 2)?;
    let sizes_at = r.p;
    ensure!(count == starts.len(), "the header and the blocks disagree");
    let end = starts.last().map_or(0, |&s| s + u32::from_le_bytes(bytes[sizes_at + 4 * (count - 1)..][..4].try_into().unwrap()) as usize);
    let mut out = bytes[..sizes_at].to_vec();
    let mut body = Vec::with_capacity(bytes.len());
    let mut sizes = Vec::with_capacity(count);
    for i in 0..count {
        let old = u32::from_le_bytes(bytes[sizes_at + 4 * i..][..4].try_into().unwrap()) as usize;
        let data = &bytes[starts[i]..starts[i] + old];
        let mut list = splices.remove(&i).unwrap_or_default();
        list.sort_by_key(|s| s.at);
        let before = body.len();
        let mut at = 0;
        for s in &list {
            ensure!(s.at >= at, "two changes overlap");
            body.extend_from_slice(&data[at..s.at]);
            body.extend_from_slice(&s.with);
            at = s.at + s.len;
        }
        body.extend_from_slice(&data[at..]);
        sizes.push((body.len() - before) as u32);
    }
    for s in &sizes {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out.extend_from_slice(&bytes[sizes_at + 4 * count..starts.first().copied().unwrap_or(sizes_at + 4 * count)]);
    out.extend_from_slice(&body);
    out.extend_from_slice(&bytes[end..]);
    Ok(out)
}

/// A copy of the NIF `bytes` in which the textures of the shapes named in `edits` are other files: `(shape, slot, path)` with the slot as
/// in [`slot`] and the path as the game writes it (`textures\a\b.dds`); an empty path leaves the slot empty. The shape's texture set is
/// changed, so a set several shapes share changes for all of them (an error). Block sizes and the header follow.
pub fn replace_textures(bytes: &[u8], edits: &[(&str, usize, &str)]) -> Result<Vec<u8>> {
    let (_, blocks, starts) = parse_blocks(bytes)?;
    let mut splices: HashMap<usize, Vec<Splice>> = HashMap::new();
    for (name, slot, path) in edits {
        let shape = blocks.iter().find_map(|b| match b {
            Some(Block::Shape(s)) if s.av.name == *name => Some(s),
            _ => None,
        });
        let shape = shape.with_context(|| format!("the file has no shape named '{name}'"))?;
        let set = match usize::try_from(shape.shader).ok().and_then(|i| blocks.get(i)) {
            Some(Some(Block::Lighting { texture_set, .. })) => usize::try_from(*texture_set).ok(),
            _ => None,
        };
        let set = set.filter(|&i| matches!(blocks.get(i), Some(Some(Block::TextureSet(_))))).with_context(|| format!("'{name}' has no texture set"))?;
        let users = blocks
            .iter()
            .filter(|b| match b {
                Some(Block::Shape(o)) => matches!(usize::try_from(o.shader).ok().and_then(|i| blocks.get(i)), Some(Some(Block::Lighting { texture_set, .. })) if usize::try_from(*texture_set).ok() == Some(set)),
                _ => false,
            })
            .count();
        ensure!(users == 1, "'{name}' shares its texture set with {} other shapes", users - 1);
        // Walk the set's strings: count, then each as a length and its bytes.
        let data = &bytes[starts[set]..];
        let n = u32::from_le_bytes(data[..4].try_into()?) as usize;
        ensure!(*slot < n, "'{name}' has {n} texture slots, not {}", slot + 1);
        let mut at = 4;
        for _ in 0..*slot {
            at += 4 + u32::from_le_bytes(data[at..at + 4].try_into()?) as usize;
        }
        let old = u32::from_le_bytes(data[at..at + 4].try_into()?) as usize;
        let mut with = (path.len() as u32).to_le_bytes().to_vec();
        with.extend_from_slice(path.as_bytes());
        splices.entry(set).or_default().push(Splice { at, len: 4 + old, with });
    }
    rebuild(bytes, &starts, splices)
}

fn assemble(blocks: &[Option<Block>], nif: &mut Nif) {
    let get = |i: i32| usize::try_from(i).ok().and_then(|i| blocks.get(i)).and_then(Option::as_ref);

    // Roots: nodes and shapes nobody lists as a child.
    let mut is_child = HashSet::new();
    for b in blocks.iter().flatten() {
        if let Block::Node(n) = b {
            is_child.extend(n.children.iter().copied().filter(|&c| c >= 0).map(|c| c as usize));
        }
    }
    // Every node's transform in the model's space (bones are found by these, wherever they hang).
    let mut worlds: HashMap<usize, Transform> = HashMap::new();
    let mut parents: HashMap<usize, usize> = HashMap::new();
    {
        let mut todo: Vec<(usize, Transform)> = blocks
            .iter()
            .enumerate()
            .filter(|(i, b)| matches!(b, Some(Block::Node(_))) && !is_child.contains(i))
            .map(|(i, _)| (i, Transform::IDENT))
            .collect();
        while let Some((i, parent)) = todo.pop() {
            if worlds.contains_key(&i) {
                continue;
            }
            if let Some(Block::Node(n)) = blocks.get(i).and_then(Option::as_ref) {
                let world = parent.then(&n.av.xf);
                worlds.insert(i, world);
                for c in n.children.iter().filter(|&&c| c >= 0).map(|&c| c as usize) {
                    todo.push((c, world));
                    parents.entry(c).or_insert(i);
                }
            }
        }
        let mut named: Vec<(usize, &str)> = worlds
            .keys()
            .filter_map(|&i| match &blocks[i] {
                Some(Block::Node(n)) if !n.av.name.is_empty() => Some((i, n.av.name.as_str())),
                _ => None,
            })
            .collect();
        named.sort_by_key(|(i, _)| *i);
        // The nearest node above that has a name.
        let place: HashMap<usize, usize> = named.iter().enumerate().map(|(at, (i, _))| (*i, at)).collect();
        let above = |i: usize| std::iter::successors(parents.get(&i), |p| parents.get(*p)).take(blocks.len()).find_map(|p| place.get(p).copied());
        nif.node_parents = named.iter().map(|(i, _)| above(*i)).collect();
        nif.nodes = named.into_iter().map(|(i, name)| (name.to_string(), worlds[&i])).collect();
    }
    let mut stack: Vec<(usize, Transform)> = blocks
        .iter()
        .enumerate()
        .filter(|(i, b)| matches!(b, Some(Block::Node(_) | Block::Shape(_))) && !is_child.contains(i))
        .map(|(i, _)| (i, Transform::IDENT))
        .rev()
        .collect();

    let mut seen = HashSet::new();
    while let Some((i, parent)) = stack.pop() {
        if !seen.insert(i) {
            continue; // a cycle or a shared child: take it once
        }
        match blocks.get(i).and_then(Option::as_ref) {
            Some(Block::Node(n)) => {
                let world = parent.then(&n.av.xf);
                let kids: Vec<i32> = match n.switch {
                    Some(k) => n.children.get(k as usize).copied().into_iter().collect(),
                    None => n.children.clone(),
                };
                for &c in kids.iter().rev().filter(|&&c| c >= 0) {
                    stack.push((c as usize, world));
                }
            }
            Some(Block::Shape(s)) => {
                match build_mesh(s, &parent, &get, &worlds) {
                    Ok(m) => nif.meshes.push(m),
                    Err(e) => nif.warnings.push(format!("shape '{}' (block {i}): {e}", s.av.name)),
                }
            }
            _ => {}
        }
    }
}

fn build_mesh<'a>(
    s: &Shape,
    parent: &Transform,
    get: &impl Fn(i32) -> Option<&'a Block>,
    worlds: &HashMap<usize, Transform>,
) -> Result<Mesh> {
    let skinned = s.skin >= 0;
    let body_parts = match get(s.skin) {
        Some(Block::SkinInstance { parts, .. }) => parts.clone(),
        _ => Vec::new(),
    };
    let geometry = if let Some(g) = &s.own {
        Some(g.clone())
    } else if skinned {
        match get(s.skin) {
            Some(Block::SkinInstance { partition, .. }) => match get(*partition) {
                // LE: the vertices are in the shape's data, the partition adds the weights and bones.
                Some(Block::SkinPartition(g)) if g.skin_only => match get(s.data) {
                    Some(Block::TriData(d)) => {
                        let mut d = d.clone();
                        d.skin_weights = g.skin_weights.clone();
                        d.skin_bones = g.skin_bones.clone();
                        d.skin_weights.resize(d.positions.len(), [0.0; 4]);
                        d.skin_bones.resize(d.positions.len(), [0; 4]);
                        Some(d)
                    }
                    _ => None,
                },
                Some(Block::SkinPartition(g)) => Some(g.clone()),
                _ => None,
            },
            _ => None,
        }
    } else {
        None
    };
    let mut geometry = geometry
        .or_else(|| match get(s.data) {
            Some(Block::TriData(g)) => Some(g.clone()),
            _ => None,
        })
        .context(if skinned { "skinned, but its skin partition couldn't be read" } else { "no geometry" })?;
    if geometry.positions.is_empty() && !s.dynamic.is_empty() {
        ensure!(s.dynamic.len() == geometry.vertices, "{} dynamic positions for {} vertices", s.dynamic.len(), geometry.vertices);
        geometry.positions = s.dynamic.clone();
    }
    // A shape with indices pointing outside its vertices is broken; drawing it would panic callers.
    let n = geometry.positions.len();
    ensure!(n > 0, "no vertices");
    ensure!(!geometry.triangles.iter().flatten().any(|&i| i as usize >= n), "a triangle uses a vertex that doesn't exist");
    // What posing needs, taken before the shape's transform is baked into the vertices.
    let skin = match (skinned, get(s.skin)) {
        (true, Some(Block::SkinInstance { data, bones, .. })) => match get(*data) {
            Some(Block::SkinData(binds)) if binds.len() == bones.len() && geometry.skin_weights.len() == n => Some(Skin {
                local_positions: geometry.positions.clone(),
                local_normals: if geometry.normals.len() == n { geometry.normals.clone() } else { vec![] },
                bones: bones
                    .iter()
                    .zip(binds)
                    .map(|(&r, bind)| SkinBone {
                        name: match get(r) {
                            Some(Block::Node(node)) => node.av.name.clone(),
                            _ => String::new(),
                        },
                        bind: *bind,
                        file_world: usize::try_from(r).ok().and_then(|i| worlds.get(&i)).copied().unwrap_or(Transform::IDENT),
                    })
                    .collect(),
                weights: geometry.skin_weights.clone(),
                indices: geometry.skin_bones.clone(),
            }),
            _ => None,
        },
        _ => None,
    };
    let mut m = Mesh {
        name: s.av.name.clone(),
        skin,
        positions: geometry.positions,
        normals: if geometry.normals.len() == n { geometry.normals } else { vec![] },
        uvs: if geometry.uvs.len() == n { geometry.uvs } else { vec![] },
        colors: if geometry.colors.len() == n { geometry.colors } else { vec![] },
        triangles: geometry.triangles,
        hidden: s.av.flags & 1 != 0,
        no_shader: s.shader < 0,
        skinned,
        body_parts,
        ..Mesh::default()
    };
    // Every shape's transform applies, skinned or not: gloves, hands and capes are stored around
    // their own origin and placed by the shape's translation (61 of 440 skinned shapes in a
    // typical install have one); armour shapes mostly have an identity transform.
    let world = parent.then(&s.av.xf);
    m.world = Some(world);
    if !world.is_ident() {
        for p in &mut m.positions {
            *p = world.point(*p);
        }
        for v in &mut m.normals {
            *v = world.rotate(*v);
        }
    }
    match get(s.shader) {
        Some(Block::Lighting { shader_type, flags1, flags2, texture_set, specular }) => {
            m.shader_type = Some(*shader_type);
            m.model_space_normals = flags1 & 0x1000 != 0;
            m.specular = *specular;
            m.double_sided = flags2 & 0x10 != 0;
            if let Some(Block::TextureSet(t)) = get(*texture_set) {
                m.textures = t.clone();
            }
        }
        Some(Block::Effect { flags2, texture }) => {
            m.double_sided = flags2 & 0x10 != 0;
            m.textures = vec![texture.clone()];
        }
        _ => {}
    }
    if let Some(Block::Alpha(a)) = get(s.alpha) {
        m.alpha = Some(*a);
    }
    Ok(m)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // ---- a small NIF writer, enough for the shapes the tests need

    fn s32(out: &mut Vec<u8>, s: &str) {
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }
    fn u32le(out: &mut Vec<u8>, v: u32) {
        out.extend_from_slice(&v.to_le_bytes());
    }
    fn f32le(out: &mut Vec<u8>, v: f32) {
        out.extend_from_slice(&v.to_le_bytes());
    }

    /// A whole file: `strings` is the string table, `blocks` are `(type, bytes)`.
    pub(crate) fn file(bs: u32, strings: &[&str], blocks: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut types: Vec<&str> = vec![];
        for (t, _) in blocks {
            if !types.contains(t) {
                types.push(t);
            }
        }
        let mut o = b"Gamebryo File Format, Version 20.2.0.7\n".to_vec();
        u32le(&mut o, VERSION_SSE);
        o.push(1);
        u32le(&mut o, 12);
        u32le(&mut o, blocks.len() as u32);
        u32le(&mut o, bs);
        o.extend_from_slice(&[1, 0, 1, 0, 1, 0]); // three empty short strings
        o.extend_from_slice(&(types.len() as u16).to_le_bytes());
        for t in &types {
            s32(&mut o, t);
        }
        for (t, _) in blocks {
            o.extend_from_slice(&(types.iter().position(|x| x == t).unwrap() as u16).to_le_bytes());
        }
        for (_, b) in blocks {
            u32le(&mut o, b.len() as u32);
        }
        u32le(&mut o, strings.len() as u32);
        u32le(&mut o, strings.iter().map(|s| s.len()).max().unwrap_or(0) as u32);
        for s in strings {
            s32(&mut o, s);
        }
        u32le(&mut o, 0);
        for (_, b) in blocks {
            o.extend_from_slice(b);
        }
        o
    }

    /// `NiAVObject`: name string index, translation, scale; no rotation.
    fn av(name: i32, t: [f32; 3], scale: f32, flags: u32) -> Vec<u8> {
        let mut o = vec![];
        o.extend_from_slice(&name.to_le_bytes());
        u32le(&mut o, 0); // extra data
        o.extend_from_slice(&(-1i32).to_le_bytes()); // controller
        u32le(&mut o, flags);
        for v in t {
            f32le(&mut o, v);
        }
        for v in [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0] {
            f32le(&mut o, v);
        }
        f32le(&mut o, scale);
        o.extend_from_slice(&(-1i32).to_le_bytes()); // collision
        o
    }

    pub(crate) fn ni_node(name: i32, t: [f32; 3], children: &[i32], switch: Option<u32>) -> Vec<u8> {
        let mut o = av(name, t, 1.0, 0);
        u32le(&mut o, children.len() as u32);
        for c in children {
            o.extend_from_slice(&c.to_le_bytes());
        }
        u32le(&mut o, 0); // effects
        if let Some(i) = switch {
            o.extend_from_slice(&[0, 0]);
            u32le(&mut o, i);
        }
        o
    }

    /// Format: float position (+ bitangent x), half UV, byte normal (+ bitangent y). 24 bytes.
    const DESC: u64 = 6 | (4 << 8) | (5 << 16) | (0xB << 44);

    fn vertex_bytes(verts: &[([f32; 3], [u16; 2], [u8; 3])]) -> Vec<u8> {
        let mut o = vec![];
        for (p, uv, n) in verts {
            for v in p {
                f32le(&mut o, *v);
            }
            f32le(&mut o, 0.0);
            for h in uv {
                o.extend_from_slice(&h.to_le_bytes());
            }
            o.extend_from_slice(&[n[0], n[1], n[2], 128]);
        }
        o
    }

    const TRI: [([f32; 3], [u16; 2], [u8; 3]); 3] = [
        ([0.0, 0.0, 0.0], [0x0000, 0x0000], [128, 128, 255]),
        ([1.0, 0.0, 0.0], [0x3C00, 0x0000], [128, 128, 255]),
        ([0.0, 1.0, 0.0], [0x0000, 0x3800], [128, 128, 255]),
    ];

    pub(crate) fn bs_tri_shape_block(name: i32, t: [f32; 3], skin: i32, shader: i32, alpha: i32, with_data: bool) -> Vec<u8> {
        let mut o = av(name, t, 1.0, 0);
        o.extend_from_slice(&[0u8; 16]);
        for r in [skin, shader, alpha] {
            o.extend_from_slice(&r.to_le_bytes());
        }
        o.extend_from_slice(&DESC.to_le_bytes());
        o.extend_from_slice(&1u16.to_le_bytes()); // triangles
        o.extend_from_slice(&3u16.to_le_bytes()); // vertices
        if with_data {
            let v = vertex_bytes(&TRI);
            u32le(&mut o, v.len() as u32 + 6); // vertices, then the one triangle
            o.extend_from_slice(&v);
            for i in [0u16, 1, 2] {
                o.extend_from_slice(&i.to_le_bytes());
            }
        } else {
            u32le(&mut o, 0);
        }
        o
    }

    fn texture_set(paths: &[&str]) -> Vec<u8> {
        let mut o = vec![];
        u32le(&mut o, paths.len() as u32);
        for p in paths {
            s32(&mut o, p);
        }
        o
    }

    fn lighting(shader_type: u32, flags2: u32, texture_set: i32) -> Vec<u8> {
        let mut o = vec![];
        u32le(&mut o, shader_type);
        o.extend_from_slice(&(-1i32).to_le_bytes());
        u32le(&mut o, 0);
        o.extend_from_slice(&(-1i32).to_le_bytes());
        u32le(&mut o, 0);
        u32le(&mut o, flags2);
        o.extend_from_slice(&[0u8; 16]);
        o.extend_from_slice(&texture_set.to_le_bytes());
        o.extend_from_slice(&[0u8; 40]); // the rest of the material, unread
        o
    }

    /// A lighting shader with the specular flag set and its shine values.
    fn lighting_shiny(texture_set: i32, glossiness: f32, color: [f32; 3], strength: f32) -> Vec<u8> {
        let mut o = vec![];
        u32le(&mut o, 0);
        o.extend_from_slice(&(-1i32).to_le_bytes());
        u32le(&mut o, 0);
        o.extend_from_slice(&(-1i32).to_le_bytes());
        u32le(&mut o, 1); // shader flags 1: specular
        u32le(&mut o, 0);
        o.extend_from_slice(&[0u8; 16]);
        o.extend_from_slice(&texture_set.to_le_bytes());
        o.extend_from_slice(&[0u8; 28]); // emissive colour and multiple, clamp mode, alpha, refraction
        for f in [glossiness, color[0], color[1], color[2], strength] {
            o.extend_from_slice(&f.to_le_bytes());
        }
        o
    }

    fn alpha(flags: u16, threshold: u8) -> Vec<u8> {
        let mut o = vec![];
        o.extend_from_slice(&(-1i32).to_le_bytes());
        u32le(&mut o, 0);
        o.extend_from_slice(&(-1i32).to_le_bytes());
        o.extend_from_slice(&flags.to_le_bytes());
        o.push(threshold);
        o
    }

    #[test]
    fn a_bone_made_larger_takes_what_hangs_under_it_along() {
        let at = |z: f32| Transform { t: [0.0, 0.0, z], ..Transform::IDENT };
        let nodes = [("Root", 0.0), ("Chest", 10.0), ("Arm", 14.0), ("Hand", 16.0), ("Leg", 5.0)].map(|(n, z)| (n.to_string(), at(z))).to_vec();
        let sk = Skeleton::from_nif(&Nif { nodes, node_parents: vec![None, Some(0), Some(1), Some(2), Some(0)], ..Nif::default() });
        let big = sk.scaled([("chest", 2.0), ("Hand", 0.5), ("Tail", 9.0)]);
        let of = |n: &str| (big.bone(n).unwrap().t[2], big.bone(n).unwrap().s);
        assert_eq!(["Root", "Chest", "Arm", "Hand", "Leg"].map(of), [(0.0, 1.0), (10.0, 2.0), (18.0, 2.0), (22.0, 1.0), (5.0, 1.0)]);
    }

    #[test]
    fn replacing_a_textures_path_changes_only_that_slot_and_the_sizes_follow() {
        let strings = ["Root", "Tri"];
        let bytes = file(
            100,
            &strings,
            &[
                ("NiNode", ni_node(0, [10.0, 0.0, 0.0], &[1], None)),
                ("BSTriShape", bs_tri_shape_block(1, [0.0, 5.0, 0.0], -1, 2, 4, true)),
                ("BSLightingShaderProperty", lighting(5, 0x10, 3)),
                ("BSShaderTextureSet", texture_set(&["textures\\a\\Diffuse.dds", "textures\\a\\normal.dds"])),
                ("NiAlphaProperty", alpha(0x1 | 0x200, 128)),
            ],
        );
        let out = replace_textures(&bytes, &[("Tri", 0, "textures\\b\\a_much_longer_name.dds"), ("Tri", 1, "")]).unwrap();
        let nif = parse(&out).unwrap();
        assert!(nif.warnings.is_empty(), "{:?}", nif.warnings);
        let m = &nif.meshes[0];
        assert_eq!(m.texture(slot::DIFFUSE), Some("textures\\b\\a_much_longer_name.dds"));
        assert_eq!(m.texture(slot::NORMAL), None);
        assert_eq!(m.positions, parse(&bytes).unwrap().meshes[0].positions, "nothing else moved");
        assert!(replace_textures(&bytes, &[("Nope", 0, "x")]).is_err());
        assert!(replace_textures(&bytes, &[("Tri", 9, "x")]).is_err());
    }

    #[test]
    fn reads_a_shape_with_material_and_baked_transforms() {
        let strings = ["Root", "Tri"];
        let bytes = file(
            100,
            &strings,
            &[
                ("NiNode", ni_node(0, [10.0, 0.0, 0.0], &[1], None)),
                ("BSTriShape", bs_tri_shape_block(1, [0.0, 5.0, 0.0], -1, 2, 4, true)),
                ("BSLightingShaderProperty", lighting(5, 0x10, 3)),
                ("BSShaderTextureSet", texture_set(&["textures\\a\\Diffuse.dds", "textures\\a\\normal.dds"])),
                ("NiAlphaProperty", alpha(0x1 | 0x200, 128)),
            ],
        );
        let nif = parse(&bytes).unwrap();
        assert!(nif.warnings.is_empty(), "{:?}", nif.warnings);
        assert_eq!(nif.meshes.len(), 1);
        let m = &nif.meshes[0];
        assert_eq!(m.name, "Tri");
        // Root translates by x+10, the shape by y+5.
        assert_eq!(m.positions, [[10.0, 5.0, 0.0], [11.0, 5.0, 0.0], [10.0, 6.0, 0.0]]);
        assert_eq!(m.triangles, [[0, 1, 2]]);
        assert_eq!(m.uvs, [[0.0, 0.0], [1.0, 0.0], [0.0, 0.5]]);
        assert!(m.normals.iter().all(|n| (n[2] - 1.0).abs() < 0.01 && n[0].abs() < 0.01));
        assert_eq!(m.texture(slot::DIFFUSE), Some("textures\\a\\Diffuse.dds"));
        assert_eq!(m.texture(slot::NORMAL), Some("textures\\a\\normal.dds"));
        assert_eq!(m.texture(slot::SPECULAR), None);
        assert_eq!(m.shader_type, Some(5));
        assert!(m.double_sided && !m.skinned && !m.hidden && !m.no_shader);
        assert_eq!(m.alpha, Some(Alpha { blend: true, test: true, threshold: 128 }));
        assert_eq!(m.specular, None, "no specular flag, no shine");
        assert_eq!(nif.bounds(), Some(([10.0, 5.0, 0.0], [11.0, 6.0, 0.0])));
    }

    #[test]
    fn skin_and_other_shader_types_get_no_shine_drawn() {
        let mut shader = lighting_shiny(3, 1.0, [1.0, 1.0, 3.0], 0.4);
        shader[..4].copy_from_slice(&5u32.to_le_bytes()); // shader type 5: skin tint
        let bytes = file(
            100,
            &["Root", "Tri"],
            &[
                ("NiNode", ni_node(0, [0.0; 3], &[1], None)),
                ("BSTriShape", bs_tri_shape_block(1, [0.0; 3], -1, 2, 3, true)),
                ("BSLightingShaderProperty", shader),
                ("BSShaderTextureSet", texture_set(&["textures\\a\\d.dds", "textures\\a\\n.dds"])),
            ],
        );
        let nif = parse(&bytes).unwrap();
        assert_eq!(nif.meshes[0].shader_type, Some(5));
        assert_eq!(nif.meshes[0].specular, None);
    }

    #[test]
    fn reads_the_shine_of_a_shader_with_the_specular_flag() {
        let bytes = file(
            100,
            &["Root", "Tri"],
            &[
                ("NiNode", ni_node(0, [0.0; 3], &[1], None)),
                ("BSTriShape", bs_tri_shape_block(1, [0.0; 3], -1, 2, 3, true)),
                ("BSLightingShaderProperty", lighting_shiny(3, 0.2, [0.5, 0.25, 1.0], 0.75)),
                ("BSShaderTextureSet", texture_set(&["textures\\a\\d.dds", "textures\\a\\n.dds"])),
            ],
        );
        let nif = parse(&bytes).unwrap();
        assert!(nif.warnings.is_empty(), "{:?}", nif.warnings);
        assert_eq!(nif.meshes[0].specular, Some(Specular { color: [0.5, 0.25, 1.0], strength: 0.75, glossiness: 0.2 }));
    }

    fn shape_with_triangles(tris: &[[u16; 3]]) -> Vec<u8> {
        let mut o = av(1, [0.0; 3], 1.0, 0);
        o.extend_from_slice(&[0u8; 16]);
        for r in [-1i32, -1, -1] {
            o.extend_from_slice(&r.to_le_bytes());
        }
        o.extend_from_slice(&DESC.to_le_bytes());
        o.extend_from_slice(&(tris.len() as u16).to_le_bytes());
        o.extend_from_slice(&3u16.to_le_bytes());
        let v = vertex_bytes(&TRI);
        u32le(&mut o, v.len() as u32 + 6 * tris.len() as u32);
        o.extend_from_slice(&v);
        for t in tris {
            for i in t {
                o.extend_from_slice(&i.to_le_bytes());
            }
        }
        o
    }

    #[test]
    fn removing_triangles_cuts_the_list_and_everything_that_counts_it() {
        let tris = [[0u16, 1, 2], [0, 2, 1], [2, 1, 0]];
        let bytes = file(100, &["Root", "Body"], &[("NiNode", ni_node(0, [0.0; 3], &[1], None)), ("BSTriShape", shape_with_triangles(&tris))]);
        let out = remove_triangles(&bytes, &[("Body", &[1])]).unwrap();
        let nif = parse(&out).unwrap();
        assert!(nif.warnings.is_empty(), "{:?}", nif.warnings);
        assert_eq!(nif.meshes[0].triangles, [[0, 1, 2], [2, 1, 0]]);
        assert_eq!(nif.meshes[0].positions.len(), 3, "the vertices stay");
        assert_eq!(out.len(), bytes.len() - 6);
        // Every triangle of a shape: the shape is taken out of the model (nothing hangs under the node any more), the rest is as it was.
        let gone = remove_triangles(&bytes, &[("Body", &[0, 1, 2])]).unwrap();
        // (The reader still lists it, as a root nobody lists; the game walks from the root, and a merge keeps what the root reaches.)
        let diff: Vec<usize> = (0..bytes.len()).filter(|&k| bytes[k] != gone[k]).collect();
        assert_eq!(diff.len(), 4, "only the node's reference to the shape changed");
        assert_eq!(&gone[diff[0]..diff[0] + 4], &(-1i32).to_le_bytes());
        assert_eq!(gone.len(), bytes.len());
        assert!(remove_triangles(&bytes, &[("Body", &[3])]).is_err());
        assert!(remove_triangles(&bytes, &[("Nope", &[0])]).is_err());
        assert_eq!(remove_triangles(&bytes, &[("Body", &[])]).unwrap(), bytes);
    }

    #[test]
    fn removing_triangles_of_a_skinned_shape_cuts_each_partitions_lists() {
        let mut partition = vec![];
        u32le(&mut partition, 1);
        let verts = vertex_bytes(&TRI);
        u32le(&mut partition, verts.len() as u32);
        u32le(&mut partition, 24);
        partition.extend_from_slice(&DESC.to_le_bytes());
        partition.extend_from_slice(&verts);
        for v in [3u16, 2, 0, 0, 0] {
            partition.extend_from_slice(&v.to_le_bytes());
        }
        partition.extend_from_slice(&[0, 0]);
        partition.push(1);
        for i in [0u16, 1, 2, 2, 1, 0] {
            partition.extend_from_slice(&i.to_le_bytes());
        }
        partition.push(0);
        partition.extend_from_slice(&[0, 0]);
        partition.extend_from_slice(&0u64.to_le_bytes());
        for i in [0u16, 1, 2, 2, 1, 0] {
            partition.extend_from_slice(&i.to_le_bytes());
        }
        let mut instance = vec![];
        instance.extend_from_slice(&(-1i32).to_le_bytes());
        instance.extend_from_slice(&2i32.to_le_bytes());
        instance.extend_from_slice(&(-1i32).to_le_bytes());
        u32le(&mut instance, 0);
        u32le(&mut instance, 1);
        instance.extend_from_slice(&0x101u16.to_le_bytes());
        instance.extend_from_slice(&32u16.to_le_bytes());
        let bytes = file(
            100,
            &["Root", "Body"],
            &[
                ("NiNode", ni_node(0, [0.0; 3], &[3], None)),
                ("BSDismemberSkinInstance", instance),
                ("NiSkinPartition", partition),
                ("BSTriShape", bs_tri_shape_block(1, [0.0; 3], 1, -1, -1, false)),
            ],
        );
        assert_eq!(parse(&bytes).unwrap().meshes[0].triangles, [[0, 1, 2], [2, 1, 0]]);
        let out = remove_triangles(&bytes, &[("Body", &[0])]).unwrap();
        let nif = parse(&out).unwrap();
        assert!(nif.warnings.is_empty(), "{:?}", nif.warnings);
        assert_eq!(nif.meshes[0].triangles, [[2, 1, 0]]);
        assert_eq!(out.len(), bytes.len() - 12, "the local list and its copy");
        assert_eq!(nif.meshes[0].body_parts, [32]);
    }

    /// With a real install (`DATA=<Data dir>`): cut a triangle from every shape of every loose model and check, with the reader, that
    /// the model still reads, the shape has one triangle fewer (the right one) and nothing else changed. Reads only.
    #[test]
    #[ignore = "needs DATA=<Data dir>"]
    fn real_models_lose_a_triangle_and_nothing_else() {
        let data = std::path::PathBuf::from(std::env::var("DATA").expect("DATA=<Data dir>"));
        let mut seen = 0;
        let mut skipped = std::collections::BTreeMap::<String, usize>::new();
        let mut stack = vec![data];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = e.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().is_none_or(|x| !x.eq_ignore_ascii_case("nif")) {
                    continue;
                }
                let bytes = std::fs::read(&path).unwrap();
                let Ok(before) = parse(&bytes) else { continue };
                for (i, m) in before.meshes.iter().enumerate().filter(|(_, m)| m.triangles.len() > 2) {
                    let k = m.triangles.len() / 2;
                    let out = match remove_triangles(&bytes, &[(m.name.as_str(), &[k])]) {
                        Ok(out) => out,
                        Err(e) => {
                            *skipped.entry(format!("{e:#}").chars().take(60).collect()).or_default() += 1;
                            continue;
                        }
                    };
                    let after = parse(&out).unwrap_or_else(|e| panic!("{}: {} no longer reads: {e:#}", path.display(), m.name));
                    assert!(after.warnings.len() <= before.warnings.len(), "{}: new warnings {:?}", path.display(), after.warnings);
                    assert_eq!(after.meshes.len(), before.meshes.len());
                    for (j, (a, b)) in after.meshes.iter().zip(&before.meshes).enumerate() {
                        assert_eq!(a.positions, b.positions, "{}", path.display());
                        if j == i {
                            let mut want = b.triangles.clone();
                            want.remove(k);
                            if a.triangles != want {
                                let at = a.triangles.iter().zip(&want).position(|(x, y)| x != y);
                                panic!("{}: {}: {} triangles, cut {k}, first different at {at:?} (after {}, expected {})", path.display(), a.name, b.triangles.len(), a.triangles.len(), want.len());
                            }
                        } else {
                            assert!(a.triangles == b.triangles, "{}: cutting '{}' changed '{}' too", path.display(), m.name, a.name);
                        }
                        assert_eq!(a.skinned, b.skinned);
                        assert_eq!(a.body_parts, b.body_parts);
                    }
                    seen += 1;
                }
            }
        }
        println!("{seen} shapes cut; not cut: {skipped:?}");
        assert!(seen > 0);
    }

    #[test]
    fn skinned_shape_takes_its_geometry_from_the_skin_partition() {
        let mut partition = vec![];
        u32le(&mut partition, 1); // partitions
        let verts = vertex_bytes(&TRI);
        u32le(&mut partition, verts.len() as u32);
        u32le(&mut partition, 24);
        partition.extend_from_slice(&DESC.to_le_bytes());
        partition.extend_from_slice(&verts);
        for v in [3u16, 1, 0, 0, 0] {
            partition.extend_from_slice(&v.to_le_bytes()); // vertices, triangles, bones, strips, weights per vertex
        }
        partition.extend_from_slice(&[0, 0]); // no vertex map, no weights
        partition.push(1); // has faces
        for i in [0u16, 1, 2] {
            partition.extend_from_slice(&i.to_le_bytes());
        }
        partition.push(0); // no bone indices
        partition.extend_from_slice(&[0, 0]);
        partition.extend_from_slice(&0u64.to_le_bytes());
        for i in [0u16, 1, 2] {
            partition.extend_from_slice(&i.to_le_bytes()); // triangles copy
        }
        let mut instance = vec![];
        instance.extend_from_slice(&(-1i32).to_le_bytes());
        instance.extend_from_slice(&2i32.to_le_bytes()); // partition = block 2
        instance.extend_from_slice(&(-1i32).to_le_bytes());
        u32le(&mut instance, 0); // bones
        u32le(&mut instance, 2); // skin partitions: (flags, body part)
        for (flags, part) in [(0x101u16, 54u16), (0x101, 37)] {
            instance.extend_from_slice(&flags.to_le_bytes());
            instance.extend_from_slice(&part.to_le_bytes());
        }
        let bytes = file(
            100,
            &["Root", "Body"],
            &[
                ("NiNode", ni_node(0, [100.0, 0.0, 0.0], &[3], None)),
                ("BSDismemberSkinInstance", instance),
                ("NiSkinPartition", partition),
                ("BSTriShape", bs_tri_shape_block(1, [0.0, 0.0, 0.0], 1, -1, -1, false)),
            ],
        );
        let nif = parse(&bytes).unwrap();
        assert!(nif.warnings.is_empty(), "{:?}", nif.warnings);
        let m = &nif.meshes[0];
        assert!(m.skinned);
        assert_eq!(m.body_parts, [54, 37], "the skin partitions' slots are read");
        // The root's offset applies to skinned shapes too, as the shape's own transform does.
        assert_eq!(m.positions[1], [101.0, 0.0, 0.0]);
        assert_eq!(m.triangles, [[0, 1, 2]]);
    }

    // ---- writing positions back

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        (0..3).all(|k| (a[k] - b[k]).abs() < 1e-4)
    }

    /// Not a test: writes each shape's own positions back into the real file named by NIF and checks it still reads the same.
    #[test]
    #[ignore]
    fn a_real_file_written_back_unchanged_reads_the_same() {
        let path = std::env::var("NIF").expect("NIF=<a .nif file>");
        let bytes = std::fs::read(&path).unwrap();
        let nif = parse(&bytes).unwrap();
        let zero: Vec<Vec<[f32; 3]>> = nif.meshes.iter().map(|m| m.moved_in_file(None, &vec![[0.0; 3]; m.positions.len()]).unwrap()).collect();
        let edits: Vec<(&str, &[[f32; 3]])> = nif.meshes.iter().zip(&zero).map(|(m, z)| (m.name.as_str(), z.as_slice())).collect();
        let out = replace_positions(&bytes, &edits).unwrap();
        assert_eq!(out.len(), bytes.len());
        let again = parse(&out).unwrap();
        assert_eq!(again.meshes.len(), nif.meshes.len());
        let mut worst = 0f32;
        for (a, b) in nif.meshes.iter().zip(&again.meshes) {
            assert_eq!(a.triangles, b.triangles);
            assert_eq!(a.uvs, b.uvs);
            for (p, q) in a.positions.iter().zip(&b.positions) {
                worst = worst.max((0..3).map(|k| (p[k] - q[k]).abs()).fold(0.0, f32::max));
            }
        }
        let differing = (0..bytes.len()).filter(|&i| bytes[i] != out[i]).count();
        println!("{path}: {} shapes, positions differ by at most {worst:e}, {differing} of {} bytes differ", nif.meshes.len(), bytes.len());
        assert!(worst < 1e-3);
    }

    /// Not a test: NIF=<file>. Counts the connected pieces of each shape by index and by position.
    #[test]
    #[ignore]
    fn diag_pieces() {
        let nif = parse(&std::fs::read(std::env::var("NIF").unwrap()).unwrap()).unwrap();
        for m in &nif.meshes {
            let n = m.positions.len();
            let comps = |key: &dyn Fn(usize) -> usize| {
                let mut parent: Vec<usize> = (0..n).collect();
                fn find(p: &mut Vec<usize>, x: usize) -> usize { let mut r = x; while p[r] != r { r = p[r]; } let mut c = x; while p[c] != r { let nx = p[c]; p[c] = r; c = nx; } r }
                for t in &m.triangles { for k in 0..3 { let (a, b) = (key(t[k] as usize), key(t[(k + 1) % 3] as usize)); let (ra, rb) = (find(&mut parent, a), find(&mut parent, b)); if ra != rb { parent[ra] = rb; } } }
                let mut sizes = std::collections::HashMap::new();
                for v in 0..n { let r = find(&mut parent, key(v)); *sizes.entry(r).or_insert(0usize) += 1; }
                let mut s: Vec<usize> = sizes.values().copied().collect(); s.sort_by(|a, b| b.cmp(a)); s
            };
            let by_index = comps(&|v| v);
            let mut first = std::collections::HashMap::new();
            let welded_key: Vec<usize> = (0..n).map(|v| { let p = m.positions[v]; *first.entry(((p[0] * 1000.0).round() as i64, (p[1] * 1000.0).round() as i64, (p[2] * 1000.0).round() as i64)).or_insert(v) }).collect();
            let by_pos = comps(&|v| welded_key[v]);
            println!("{}: {} vertices; pieces by index {} (largest {:?}); pieces after merging vertices at the same spot {} (largest {:?})", m.name, n, by_index.len(), &by_index[..by_index.len().min(6)], by_pos.len(), &by_pos[..by_pos.len().min(6)]);
        }
    }

    #[test]
    fn a_three_by_three_inverse_undoes_the_map() {
        let m: Mat3 = [[2.0, 0.5, 0.0], [-0.3, 1.5, 0.2], [0.1, 0.0, 0.8]];
        let inv = mat_inverse(&m).unwrap();
        let v = [1.0, -2.0, 3.0];
        assert!(close(mat_apply(&inv, mat_apply(&m, v)), v));
        assert!(mat_inverse(&[[1.0, 2.0, 3.0], [2.0, 4.0, 6.0], [0.0, 0.0, 1.0]]).is_none(), "a flat map has no inverse");
    }

    #[test]
    fn replacing_positions_changes_those_bytes_and_the_bounding_sphere_and_nothing_else() {
        let bytes = file(100, &["Root", "Tri"], &[("NiNode", ni_node(0, [10.0, 0.0, 0.0], &[1], None)), ("BSTriShape", bs_tri_shape_block(1, [0.0, 5.0, 0.0], -1, -1, -1, true))]);
        let new = [[1.0, 2.0, 3.0], [4.0, 2.0, 3.0], [1.0, 6.0, 3.0]];
        let out = replace_positions(&bytes, &[("Tri", &new)]).unwrap();
        assert_eq!(out.len(), bytes.len());
        let nif = parse(&out).unwrap();
        // Stored positions are as given; the node and shape offsets still apply: (10, 5, 0).
        assert_eq!(nif.meshes[0].positions[1], [14.0, 7.0, 3.0]);
        // Only whole floats changed: 3 positions x 3 floats, plus the 4 of the bounding sphere.
        let changed: Vec<usize> = (0..bytes.len()).filter(|&i| bytes[i] != out[i]).collect();
        assert!(!changed.is_empty() && changed.len() <= 3 * 3 * 4 + 4 * 4, "{} bytes changed", changed.len());
        // The UVs and normals are as they were.
        assert_eq!(nif.meshes[0].uvs, parse(&bytes).unwrap().meshes[0].uvs);
        assert_eq!(nif.meshes[0].normals, parse(&bytes).unwrap().meshes[0].normals);
        // A wrong name or count is an error and not a half-written file.
        assert!(replace_positions(&bytes, &[("Nope", &new)]).is_err());
        assert!(replace_positions(&bytes, &[("Tri", &new[..2])]).is_err());
    }

    /// A skinned SE shape (no vertices of its own; the buffer is in its skin partition).
    fn skinned_file() -> Vec<u8> {
        let mut partition = vec![];
        u32le(&mut partition, 1);
        let verts = vertex_bytes(&TRI);
        u32le(&mut partition, verts.len() as u32);
        u32le(&mut partition, 24);
        partition.extend_from_slice(&DESC.to_le_bytes());
        partition.extend_from_slice(&verts);
        for v in [3u16, 1, 0, 0, 0] {
            partition.extend_from_slice(&v.to_le_bytes());
        }
        partition.extend_from_slice(&[0, 0]);
        partition.push(1);
        for i in [0u16, 1, 2] {
            partition.extend_from_slice(&i.to_le_bytes());
        }
        partition.push(0);
        partition.extend_from_slice(&[0, 0]);
        partition.extend_from_slice(&0u64.to_le_bytes());
        for i in [0u16, 1, 2] {
            partition.extend_from_slice(&i.to_le_bytes());
        }
        let mut instance = vec![];
        instance.extend_from_slice(&(-1i32).to_le_bytes());
        instance.extend_from_slice(&2i32.to_le_bytes());
        instance.extend_from_slice(&(-1i32).to_le_bytes());
        u32le(&mut instance, 0);
        u32le(&mut instance, 1);
        instance.extend_from_slice(&0x101u16.to_le_bytes());
        instance.extend_from_slice(&32u16.to_le_bytes());
        file(
            100,
            &["Root", "Body"],
            &[
                ("NiNode", ni_node(0, [0.0; 3], &[3], None)),
                ("BSDismemberSkinInstance", instance),
                ("NiSkinPartition", partition),
                ("BSTriShape", bs_tri_shape_block(1, [0.0, 0.0, 0.0], 1, -1, -1, false)),
            ],
        )
    }

    #[test]
    fn a_skinned_shapes_positions_are_written_into_its_skin_partition() {
        let bytes = skinned_file();
        let new = [[0.0, 0.0, 1.0], [2.0, 0.0, 1.0], [0.0, 2.0, 1.0]];
        let out = replace_positions(&bytes, &[("Body", &new)]).unwrap();
        let nif = parse(&out).unwrap();
        assert!(nif.warnings.is_empty(), "{:?}", nif.warnings);
        assert_eq!(nif.meshes[0].positions, new);
        assert_eq!(nif.meshes[0].triangles, [[0, 1, 2]], "the triangles are untouched");
    }

    #[test]
    fn a_change_in_what_is_drawn_becomes_the_change_in_the_file_through_the_shapes_transform() {
        // A shape under a node moved by (10, 0, 0) with its own scale of 2: drawn = 10 + 2 * stored.
        let strings = ["Root", "Tri"];
        let mut shape = bs_tri_shape_block(1, [0.0, 0.0, 0.0], -1, -1, -1, true);
        // The shape's scale is 2: it follows the translation and the 3x3 rotation in its NiAVObject.
        let at = 4 + 4 + 4 + 4 + 12 + 36;
        shape[at..at + 4].copy_from_slice(&2.0f32.to_le_bytes());
        let bytes = file(100, &strings, &[("NiNode", ni_node(0, [10.0, 0.0, 0.0], &[1], None)), ("BSTriShape", shape)]);
        let mesh = parse(&bytes).unwrap().meshes.remove(0);
        assert_eq!(mesh.positions[1], [12.0, 0.0, 0.0], "drawn = 10 + 2 * (1, 0, 0)");
        // Draw the whole shape 4 units further up and the second vertex 2 units further along x.
        let deltas = [[0.0, 0.0, 4.0], [2.0, 0.0, 4.0], [0.0, 0.0, 4.0]];
        let local = mesh.moved_in_file(None, &deltas).unwrap();
        assert!(close(local[0], [0.0, 0.0, 2.0]), "4 drawn is 2 stored: {:?}", local[0]);
        assert!(close(local[1], [2.0, 0.0, 2.0]), "{:?}", local[1]);
        let out = replace_positions(&bytes, &[("Tri", &local)]).unwrap();
        let after = parse(&out).unwrap().meshes.remove(0);
        for v in 0..3 {
            let want = [mesh.positions[v][0] + deltas[v][0], mesh.positions[v][1] + deltas[v][1], mesh.positions[v][2] + deltas[v][2]];
            assert!(close(after.positions[v], want), "vertex {v}: {:?} wanted {want:?}", after.positions[v]);
        }
    }

    #[test]
    fn a_change_in_what_is_drawn_becomes_the_change_in_the_file_through_the_bones_it_is_posed_by() {
        // Two bones, one turned a quarter about z and one moved, weights between them; vertices as stored.
        let quarter = Transform { t: [1.0, 2.0, 3.0], r: [[0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]], s: 1.0 };
        let moved = Transform { t: [-4.0, 0.5, 0.0], r: Transform::IDENT.r, s: 1.5 };
        let skeleton = Skeleton::from_bones([("A".to_string(), quarter), ("B".to_string(), moved)]);
        let skin_with = |local: Vec<[f32; 3]>| Skin {
            local_positions: local,
            local_normals: vec![],
            bones: ["A", "B"].iter().map(|n| SkinBone { name: n.to_string(), bind: Transform::IDENT, file_world: Transform::IDENT }).collect(),
            weights: vec![[1.0, 0.0, 0.0, 0.0], [0.5, 0.5, 0.0, 0.0], [0.2, 0.8, 0.0, 0.0]],
            indices: vec![[0, 1, 0, 0]; 3],
        };
        let stored = vec![[0.0, 0.0, 0.0], [1.0, 2.0, 0.5], [-3.0, 1.0, 2.0]];
        let mesh_with = |local: Vec<[f32; 3]>| {
            let mut m = Mesh { positions: local.clone(), skin: Some(skin_with(local)), skinned: true, world: Some(Transform::IDENT), ..Mesh::default() };
            m = m.pose(&skeleton);
            m
        };
        let before = mesh_with(stored.clone());
        let deltas = [[0.0, 0.0, 2.0], [1.0, -1.0, 0.0], [0.5, 0.5, 0.5]];
        let local = before.moved_in_file(Some(&skeleton), &deltas).unwrap();
        // The stored vertices are not just moved by the delta: bones turned and scaled it...
        assert!(!close(local[1], [stored[1][0] + deltas[1][0], stored[1][1] + deltas[1][1], stored[1][2] + deltas[1][2]]));
        // ...but posing them again draws every vertex exactly `deltas` further.
        let after = mesh_with(local);
        for v in 0..3 {
            let want = [before.positions[v][0] + deltas[v][0], before.positions[v][1] + deltas[v][1], before.positions[v][2] + deltas[v][2]];
            assert!(close(after.positions[v], want), "vertex {v}: {:?} wanted {want:?}", after.positions[v]);
        }
    }

    /// A skinned `BSDynamicTriShape` the way hair is stored: the partition's vertices have UVs and
    /// normals but no positions, and the shape ends with its positions as 16-byte vectors.
    fn dynamic_hair(positions: &[[f32; 3]], particle: u32) -> Vec<u8> {
        let mut verts = vec![];
        for (_, uv, n) in &TRI {
            for h in uv {
                verts.extend_from_slice(&h.to_le_bytes());
            }
            verts.extend_from_slice(&[n[0], n[1], n[2], 128]);
        }
        let desc: u64 = 2 | (1 << 16) | (0xA << 44); // 8 bytes: UV, then normal
        let mut partition = vec![];
        u32le(&mut partition, 1);
        u32le(&mut partition, verts.len() as u32);
        u32le(&mut partition, 8);
        partition.extend_from_slice(&desc.to_le_bytes());
        partition.extend_from_slice(&verts);
        for v in [3u16, 1, 0, 0, 0] {
            partition.extend_from_slice(&v.to_le_bytes());
        }
        partition.extend_from_slice(&[0, 0, 1]);
        for i in [0u16, 1, 2] {
            partition.extend_from_slice(&i.to_le_bytes());
        }
        partition.push(0);
        partition.extend_from_slice(&[0, 0]);
        partition.extend_from_slice(&0u64.to_le_bytes());
        for i in [0u16, 1, 2] {
            partition.extend_from_slice(&i.to_le_bytes());
        }
        let mut instance = vec![];
        instance.extend_from_slice(&(-1i32).to_le_bytes());
        instance.extend_from_slice(&2i32.to_le_bytes());
        instance.extend_from_slice(&(-1i32).to_le_bytes());
        u32le(&mut instance, 0);
        let mut shape = bs_tri_shape_block(1, [0.0; 3], 1, -1, -1, false);
        u32le(&mut shape, particle);
        u32le(&mut shape, positions.len() as u32 * 16);
        for p in positions {
            for c in p {
                f32le(&mut shape, *c);
            }
            f32le(&mut shape, 0.5); // the morph weight, unused
        }
        file(
            100,
            &["Root", "Hair"],
            &[
                ("NiNode", ni_node(0, [0.0, 0.0, 0.0], &[3], None)),
                ("NiSkinInstance", instance),
                ("NiSkinPartition", partition),
                ("BSDynamicTriShape", shape),
            ],
        )
    }

    #[test]
    fn dynamic_tri_shape_takes_its_positions_from_the_end_of_the_shape() {
        let nif = parse(&dynamic_hair(&[[0.0, 0.0, 120.0], [1.0, 0.0, 120.0], [0.0, 1.0, 121.0]], 0)).unwrap();
        assert!(nif.warnings.is_empty(), "{:?}", nif.warnings);
        assert!(nif.unsupported.is_empty());
        let m = &nif.meshes[0];
        assert!(m.skinned);
        assert_eq!(m.positions, [[0.0, 0.0, 120.0], [1.0, 0.0, 120.0], [0.0, 1.0, 121.0]]);
        assert_eq!(m.triangles, [[0, 1, 2]]);
        assert_eq!(m.uvs, [[0.0, 0.0], [1.0, 0.0], [0.0, 0.5]], "UVs come from the partition");
        assert_eq!(m.normals.len(), 3);
    }

    #[test]
    fn shifting_a_face_shape_moves_its_vertices_and_nothing_else() {
        let before = dynamic_hair(&[[0.0, 0.0, 120.0], [1.0, 0.0, 120.0], [0.0, 1.0, 121.0]], 0);
        let after = shift_dynamic(&before, &[("Hair", vec![[0.0; 3], [0.5, 0.0, -1.0], [0.0; 3]])]).unwrap();
        assert_eq!(parse(&after).unwrap().meshes[0].positions, [[0.0, 0.0, 120.0], [1.5, 0.0, 119.0], [0.0, 1.0, 121.0]]);
        assert_eq!(before.len(), after.len());
        assert!(before.iter().zip(&after).filter(|(a, b)| a != b).count() <= 8);
        assert!(shift_dynamic(&before, &[("Hair", vec![[0.0; 3]])]).is_err());
        assert!(shift_dynamic(&before, &[("Beard", vec![])]).is_err());
    }

    #[test]
    fn dynamic_tri_shape_with_the_wrong_amount_of_positions_is_refused() {
        let nif = parse(&dynamic_hair(&[[0.0; 3], [1.0, 0.0, 0.0]], 0)).unwrap();
        assert!(nif.meshes.is_empty(), "two positions for three vertices");
        assert!(!nif.warnings.is_empty());
        let nif = parse(&dynamic_hair(&[[0.0; 3]; 3], 7)).unwrap();
        assert!(nif.meshes.is_empty() && nif.warnings[0].contains("particle"), "{:?}", nif.warnings);
    }

    #[test]
    fn old_style_ni_tri_shape_with_data() {
        let mut shape = av(0, [0.0; 3], 2.0, 1); // scale 2, hidden
        shape.extend_from_slice(&1i32.to_le_bytes()); // data
        shape.extend_from_slice(&(-1i32).to_le_bytes()); // skin
        u32le(&mut shape, 0); // materials
        shape.extend_from_slice(&(-1i32).to_le_bytes());
        shape.push(0);
        shape.extend_from_slice(&(-1i32).to_le_bytes()); // shader
        shape.extend_from_slice(&(-1i32).to_le_bytes()); // alpha
        let mut data = vec![];
        data.extend_from_slice(&0i32.to_le_bytes());
        data.extend_from_slice(&3u16.to_le_bytes());
        data.extend_from_slice(&[0, 0, 1]); // keep, compress, has vertices
        for v in [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            for c in v {
                f32le(&mut data, c);
            }
        }
        data.extend_from_slice(&1u16.to_le_bytes()); // BS flags: one UV set
        u32le(&mut data, 0); // material crc
        data.push(0); // no normals
        data.extend_from_slice(&[0u8; 16]); // bounding sphere
        data.push(0); // no colours
        for uv in [[0.0f32, 0.0], [1.0, 0.0], [0.0, 1.0]] {
            for c in uv {
                f32le(&mut data, c);
            }
        }
        data.extend_from_slice(&[0, 0]);
        data.extend_from_slice(&(-1i32).to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes()); // triangles
        u32le(&mut data, 3);
        data.push(1);
        for i in [0u16, 2, 1] {
            data.extend_from_slice(&i.to_le_bytes());
        }
        data.extend_from_slice(&0u16.to_le_bytes()); // match groups
        for stream in [100, 83] {
        let bytes = file(stream, &["Old"], &[("NiTriShape", shape.clone()), ("NiTriShapeData", data.clone())]);
        let nif = parse(&bytes).unwrap();
        assert!(nif.warnings.is_empty(), "{:?}", nif.warnings);
        let m = &nif.meshes[0];
        assert_eq!(m.positions[1], [2.0, 0.0, 0.0], "scale is baked in (stream {stream})");
        assert_eq!(m.triangles, [[0, 2, 1]]);
        assert_eq!(m.uvs.len(), 3);
        assert!(m.hidden && m.no_shader);
        }
    }

    #[test]
    fn an_le_skin_partition_gives_weights_and_global_bones_per_shape_vertex() {
        // One partition over 3 vertices, its bones [5, 7], the vertex map reversing the vertices.
        let mut b = vec![];
        u32le(&mut b, 1);
        for v in [3u16, 1, 2, 0, 4] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        for bone in [5u16, 7] {
            b.extend_from_slice(&bone.to_le_bytes());
        }
        b.push(1);
        for v in [2u16, 1, 0] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.push(1);
        for k in 0..3 {
            for w in [0.75f32, 0.25, 0.0, 0.0] {
                f32le(&mut b, if k == 1 { 1.0 - w } else { w });
            }
        }
        b.push(1); // has faces: this partition's one triangle, local indices
        for i in [0u16, 1, 2] {
            b.extend_from_slice(&i.to_le_bytes());
        }
        b.push(1);
        for k in 0..3u8 {
            b.extend_from_slice(&[k % 2, (k + 1) % 2, 0, 0]);
        }
        b.extend_from_slice(&[0, 0]); // LOD level and a flag
        let g = skin_partition_le(&mut Reader::new(&b)).unwrap();
        // Partition vertex 0 is shape vertex 2: bones local [0, 1] are the skin's [5, 7].
        assert_eq!(g.skin_bones[2], [5, 7, 5, 5]);
        assert_eq!(g.skin_weights[2], [0.75, 0.25, 0.0, 0.0]);
        assert_eq!(g.skin_bones[1], [7, 5, 5, 5]);
        assert_eq!(g.skin_weights[0], [0.75, 0.25, 0.0, 0.0]);
        assert!(g.skin_only && g.positions.is_empty());
    }

    #[test]
    fn switch_node_shows_only_the_chosen_child() {
        let bytes = file(
            100,
            &["Switch", "A", "B"],
            &[
                ("NiSwitchNode", ni_node(0, [0.0; 3], &[1, 2], Some(1))),
                ("BSTriShape", bs_tri_shape_block(1, [0.0; 3], -1, -1, -1, true)),
                ("BSTriShape", bs_tri_shape_block(2, [0.0; 3], -1, -1, -1, true)),
            ],
        );
        let nif = parse(&bytes).unwrap();
        assert_eq!(nif.meshes.len(), 1);
        assert_eq!(nif.meshes[0].name, "B");
    }

    #[test]
    fn other_versions_and_foreign_files_are_recognised_not_parsed() {
        let fo4 = file(130, &[], &[("NiNode", ni_node(-1, [0.0; 3], &[], None))]);
        let e = parse(&fo4).unwrap_err();
        assert_eq!(e.downcast_ref::<LegacyFormat>(), Some(&LegacyFormat { bs_version: 130 }));
        assert!(e.to_string().contains("isn't Skyrim SE's"));
        assert!(parse(&file(83, &[], &[("NiNode", ni_node(-1, [0.0; 3], &[], None))])).is_ok(), "LE is read");
        assert!(parse(b"not a nif at all").is_err());
        assert!(parse(b"").is_err());
    }

    #[test]
    fn a_bad_block_is_a_warning_and_the_rest_still_loads() {
        let mut bad = bs_tri_shape_block(1, [0.0; 3], -1, -1, -1, true);
        // Corrupt the vertex descriptor so the layout doesn't add up.
        let desc_at = av(1, [0.0; 3], 1.0, 0).len() + 16 + 12;
        bad[desc_at + 5] = 0xF0;
        let bytes = file(
            100,
            &["Root", "Bad", "Good"],
            &[
                ("NiNode", ni_node(0, [0.0; 3], &[1, 2], None)),
                ("BSTriShape", bad),
                ("BSTriShape", bs_tri_shape_block(2, [0.0; 3], -1, -1, -1, true)),
                ("NiTriStrips", vec![0; 8]),
                ("bhkRigidBody", vec![0; 8]),
            ],
        );
        let nif = parse(&bytes).unwrap();
        assert_eq!(nif.meshes.len(), 1);
        assert_eq!(nif.meshes[0].name, "Good");
        assert_eq!(nif.warnings.len(), 1, "{:?}", nif.warnings);
        assert!(nif.warnings[0].contains("block 1 (BSTriShape)"));
        assert_eq!(nif.unsupported, ["NiTriStrips"], "collision isn't visible geometry");
    }

    #[test]
    fn out_of_range_triangles_drop_the_shape() {
        let mut shape = bs_tri_shape_block(0, [0.0; 3], -1, -1, -1, true);
        let n = shape.len();
        shape[n - 2..].copy_from_slice(&9u16.to_le_bytes()); // last index 9, but 3 vertices
        let nif = parse(&file(100, &["X"], &[("BSTriShape", shape)])).unwrap();
        assert!(nif.meshes.is_empty());
        assert!(nif.warnings[0].contains("vertex that doesn't exist"), "{:?}", nif.warnings);
    }

    #[test]
    fn child_cycles_terminate() {
        let bytes = file(100, &["A", "B"], &[("NiNode", ni_node(0, [0.0; 3], &[1], None)), ("NiNode", ni_node(1, [0.0; 3], &[0], None))]);
        let nif = parse(&bytes).unwrap();
        assert!(nif.meshes.is_empty());
    }

    // ---- posing on a skeleton

    fn xf52(t: [f32; 3]) -> Vec<u8> {
        let mut o = vec![];
        for v in [1.0f32, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0] {
            f32le(&mut o, v);
        }
        for v in t {
            f32le(&mut o, v);
        }
        f32le(&mut o, 1.0);
        o
    }

    /// A skinned shape of three vertices on bones A and B, in a model whose own bones are both at
    /// the origin: vertex 0 is all A, vertex 1 all B, vertex 2 half and half.
    fn skinned_model() -> Vec<u8> {
        let verts: [([f32; 3], [u16; 4], [u8; 4]); 3] = [
            ([0.0, 0.0, 0.0], [0x3C00, 0, 0, 0], [0, 0, 0, 0]),
            ([1.0, 0.0, 0.0], [0x3C00, 0, 0, 0], [1, 0, 0, 0]),
            ([0.0, 1.0, 0.0], [0x3800, 0x3800, 0, 0], [0, 1, 0, 0]),
        ];
        let desc: u64 = 7 | (4 << 28) | (0x41 << 44); // position and skin data: 16 + 12 bytes
        let mut stream = vec![];
        for (p, w, b) in verts {
            for c in p {
                f32le(&mut stream, c);
            }
            f32le(&mut stream, 0.0);
            for h in w {
                stream.extend_from_slice(&h.to_le_bytes());
            }
            stream.extend_from_slice(&b);
        }
        let mut partition = vec![];
        u32le(&mut partition, 1);
        u32le(&mut partition, stream.len() as u32);
        u32le(&mut partition, 28);
        partition.extend_from_slice(&desc.to_le_bytes());
        partition.extend_from_slice(&stream);
        for v in [3u16, 1, 2, 0, 0] {
            partition.extend_from_slice(&v.to_le_bytes()); // vertices, triangles, bones, strips, weights per vertex
        }
        for b in [0u16, 1] {
            partition.extend_from_slice(&b.to_le_bytes());
        }
        partition.extend_from_slice(&[0, 0, 1]); // no vertex map, no weights, has faces
        for i in [0u16, 1, 2] {
            partition.extend_from_slice(&i.to_le_bytes());
        }
        partition.push(0);
        partition.extend_from_slice(&[0, 0]);
        partition.extend_from_slice(&0u64.to_le_bytes());
        for i in [0u16, 1, 2] {
            partition.extend_from_slice(&i.to_le_bytes());
        }
        let mut instance = vec![];
        instance.extend_from_slice(&5i32.to_le_bytes()); // skin data
        instance.extend_from_slice(&6i32.to_le_bytes()); // partition
        instance.extend_from_slice(&0i32.to_le_bytes()); // skeleton root
        u32le(&mut instance, 2);
        instance.extend_from_slice(&1i32.to_le_bytes());
        instance.extend_from_slice(&2i32.to_le_bytes());
        u32le(&mut instance, 0);
        let mut data = xf52([0.0; 3]);
        u32le(&mut data, 2);
        data.push(0);
        for _ in 0..2 {
            data.extend(xf52([0.0; 3])); // bind: the bones are at the origin
            data.extend_from_slice(&[0u8; 16]);
            data.extend_from_slice(&0u16.to_le_bytes());
        }
        file(
            100,
            &["Root", "BoneA", "BoneB", "Shape"],
            &[
                ("NiNode", ni_node(0, [0.0; 3], &[1, 2, 3], None)),
                ("NiNode", ni_node(1, [0.0; 3], &[], None)),
                ("NiNode", ni_node(2, [0.0; 3], &[], None)),
                ("BSTriShape", bs_tri_shape_block(3, [0.0; 3], 4, -1, -1, false)),
                ("BSDismemberSkinInstance", instance),
                ("NiSkinData", data),
                ("NiSkinPartition", partition),
            ],
        )
    }

    /// A model that is only a skeleton: bone A at `a`, bone B at the origin.
    fn skeleton_model(a: [f32; 3]) -> Vec<u8> {
        file(
            100,
            &["Root", "BoneA", "BoneB"],
            &[
                ("NiNode", ni_node(0, [0.0; 3], &[1, 2], None)),
                ("NiNode", ni_node(1, a, &[], None)),
                ("NiNode", ni_node(2, [0.0; 3], &[], None)),
            ],
        )
    }

    #[test]
    fn posing_moves_each_vertex_by_its_bones_in_the_skeleton() {
        let nif = parse(&skinned_model()).unwrap();
        assert!(nif.warnings.is_empty(), "{:?}", nif.warnings);
        let mesh = &nif.meshes[0];
        let skin = mesh.skin.as_ref().expect("skin data is read");
        assert_eq!(skin.bone_names().collect::<Vec<_>>(), ["BoneA", "BoneB"]);
        assert_eq!(mesh.positions, [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]], "stored pose");

        // The game's skeleton has bone A 10 forward: vertices on A move with it, B's stay, half and half moves half.
        let skeleton = Skeleton::from_nif(&parse(&skeleton_model([0.0, 10.0, 0.0])).unwrap());
        assert_eq!(skeleton.len(), 3);
        let posed = mesh.pose(&skeleton);
        assert_eq!(posed.positions, [[0.0, 10.0, 0.0], [1.0, 0.0, 0.0], [0.0, 6.0, 0.0]]);

        // A skeleton equal to the model's own leaves it as stored (bone names match in any case).
        let same = Skeleton::from_nif(&parse(&skeleton_model([0.0; 3])).unwrap());
        assert_eq!(mesh.pose(&same).positions, mesh.positions);
        // A bone the skeleton lacks falls back to the model's own.
        let only_a = Skeleton { bones: [("bonea".to_string(), Transform { t: [0.0, 10.0, 0.0], ..Transform::IDENT })].into(), ..Skeleton::default() };
        assert_eq!(mesh.pose(&only_a).positions, posed.positions);
        assert!(only_a.bone("BONEA").is_some() && only_a.bone("nothing").is_none());
        // Posing leaves everything but the vertices alone, and unskinned shapes pass through.
        assert_eq!(posed.triangles, mesh.triangles);
        let flat = Mesh { positions: vec![[1.0, 2.0, 3.0]], ..Mesh::default() };
        assert_eq!(flat.pose(&skeleton).positions, flat.positions);
    }

    /// Whatever is done to a valid file, parsing must return, not panic or allocate wildly.
    #[test]
    fn damaged_files_never_panic() {
        let bytes = file(
            100,
            &["Root", "Tri"],
            &[
                ("NiNode", ni_node(0, [0.0; 3], &[1], None)),
                ("BSTriShape", bs_tri_shape_block(1, [0.0; 3], -1, 2, 4, true)),
                ("BSLightingShaderProperty", lighting(0, 0, 3)),
                ("BSShaderTextureSet", texture_set(&["a.dds"])),
                ("NiAlphaProperty", alpha(0, 0)),
            ],
        );
        for cut in 0..bytes.len() {
            let _ = parse(&bytes[..cut]);
        }
        for i in 0..bytes.len() {
            for v in [0x00u8, 0xFF, 0x7F, 0x80] {
                let mut b = bytes.clone();
                b[i] = v;
                let _ = parse(&b);
            }
        }
    }

    /// Read-only sweep of a real install: every `.nif`, loose and in archives.
    /// Skipped unless `SKYPLUG_TEST_GAME_DIR` is set (see the crate README).
    #[test]
    fn real_install_meshes() {
        use crate::steam::{DEFAULT_APPID, GameInstall};
        use crate::GamePaths;
        let Some(dir) = std::env::var_os("SKYPLUG_TEST_GAME_DIR") else {
            eprintln!("SKYPLUG_TEST_GAME_DIR not set; skipping");
            return;
        };
        let prefix = std::env::var_os("SKYPLUG_TEST_PREFIX").map(std::path::PathBuf::from);
        let paths = GamePaths::new(&GameInstall::new(std::path::PathBuf::from(dir), prefix).unwrap(), DEFAULT_APPID);
        let resolver = paths.asset_resolver().unwrap();

        let mut files: Vec<(String, Vec<u8>)> = vec![];
        fn walk(dir: &std::path::Path, out: &mut Vec<(String, Vec<u8>)>) {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("nif")) {
                    out.push((format!("loose {}", p.display()), std::fs::read(&p).unwrap()));
                }
            }
        }
        walk(&paths.data_dir.join(resolver_dir_name(&paths)), &mut files);
        for a in resolver.archives() {
            for (i, e) in a.entries().iter().enumerate() {
                if e.path.to_ascii_lowercase().ends_with(".nif") {
                    files.push((format!("{} in {}", e.path, a.path().file_name().unwrap().to_string_lossy()), a.read(i).unwrap()));
                }
            }
        }

        let (mut ok, mut legacy, mut failed, mut meshes, mut skinned, mut warned) = (0, 0, 0, 0, 0, 0);
        let mut warnings: std::collections::BTreeMap<String, (usize, String)> = Default::default();
        let mut unsupported: std::collections::BTreeMap<String, usize> = Default::default();
        let mut failures: Vec<String> = vec![];
        let mut empty = 0;
        for (name, bytes) in &files {
            match parse(bytes) {
                Ok(n) => {
                    ok += 1;
                    meshes += n.meshes.len();
                    skinned += n.meshes.iter().filter(|m| m.skinned).count();
                    if n.meshes.is_empty() {
                        empty += 1;
                    }
                    if !n.warnings.is_empty() {
                        warned += 1;
                    }
                    for w in &n.warnings {
                        // Group by the message without block numbers.
                        let key: String = w.split_once(": ").map_or(w.as_str(), |x| x.1).chars().take(70).collect();
                        let e = warnings.entry(key).or_insert((0, name.clone()));
                        e.0 += 1;
                    }
                    for u in n.unsupported {
                        *unsupported.entry(u).or_default() += 1;
                    }
                }
                Err(e) if e.downcast_ref::<LegacyFormat>().is_some() => legacy += 1,
                Err(e) => {
                    failed += 1;
                    failures.push(format!("{name}: {e:#}"));
                }
            }
        }
        eprintln!("{} files: {ok} parsed ({meshes} meshes, {skinned} skinned, {empty} with no mesh, {warned} with warnings), {legacy} LE, {failed} failed", files.len());
        for (k, (n, example)) in &warnings {
            eprintln!("  warning x{n}: {k}   e.g. {example}");
        }
        for (k, n) in &unsupported {
            eprintln!("  unsupported x{n}: {k}");
        }
        for f in failures.iter().take(10) {
            eprintln!("  FAILED {f}");
        }
        assert_eq!(failed, 0);
    }

    fn resolver_dir_name(paths: &crate::GamePaths) -> std::path::PathBuf {
        // The meshes folder as spelled on disk.
        std::fs::read_dir(&paths.data_dir)
            .into_iter()
            .flatten()
            .flatten()
            .find(|e| e.file_name().eq_ignore_ascii_case("meshes"))
            .map(|e| e.file_name().into())
            .unwrap_or_else(|| "meshes".into())
    }

    /// Read-only run over a real install (skipped unless `SKYPLUG_TEST_GAME_DIR` is set): every
    /// skinned shape, posed on its own bones (must come out as stored) and on the game's female
    /// skeleton (what moves, and by how much).
    #[test]
    fn real_install_posing() {
        use crate::GamePaths;
        use crate::steam::{DEFAULT_APPID, GameInstall};
        let Some(dir) = std::env::var_os("SKYPLUG_TEST_GAME_DIR") else {
            eprintln!("SKYPLUG_TEST_GAME_DIR not set; skipping");
            return;
        };
        let prefix = std::env::var_os("SKYPLUG_TEST_PREFIX").map(std::path::PathBuf::from);
        let paths = GamePaths::new(&GameInstall::new(std::path::PathBuf::from(dir), prefix).unwrap(), DEFAULT_APPID);
        let resolver = paths.asset_resolver().unwrap();
        let skeleton_bytes = resolver.read_asset("meshes/actors/character/character assets female/skeleton_female.nif").unwrap().expect("the game's skeleton");
        let skeleton = Skeleton::from_nif(&parse(&skeleton_bytes).unwrap());
        eprintln!("skeleton_female.nif: {} named nodes", skeleton.len());

        // The models armours are worn as: what the preview poses. (Every NIF would include
        // animated props and creatures, whose bones are driven by animation, not a bind pose.)
        let catalog = crate::armour::ArmourCatalog::for_game(&paths).unwrap();
        let mut names: Vec<String> = vec![];
        for (plugin, _) in catalog.plugins_with_armours() {
            for a in catalog.armours_in(&plugin, Some(&resolver)).unwrap() {
                names.extend(a.female.models);
            }
        }
        // Creature skins are armour records too, but they hang on their own skeletons.
        names.retain(|n| !n.starts_with("meshes/actors/") || n.starts_with("meshes/actors/character/"));
        names.sort();
        names.dedup();
        eprintln!("{} worn models", names.len());
        let shift = |a: &[[f32; 3]], b: &[[f32; 3]]| a.iter().zip(b).map(|(p, q)| ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt()).fold(0f32, f32::max);
        let (mut skinned, mut own_off, mut moved) = (0, 0, 0);
        let mut by_shift: std::collections::BTreeMap<String, usize> = Default::default();
        let mut examples = vec![];
        let mut own_examples: Vec<String> = vec![];
        let mut own_kinds: std::collections::BTreeMap<String, usize> = Default::default();
        for name in &names {
            let Ok(Some(bytes)) = resolver.read_asset(name) else { continue };
            let Ok(nif) = parse(&bytes) else { continue };
            let own = Skeleton::from_nif(&nif);
            for m in nif.meshes.iter().filter(|m| m.skin.is_some()) {
                skinned += 1;
                let own_shift = shift(&m.pose(&own).positions, &m.positions);
                if own_shift > 0.01 {
                    own_off += 1;
                    let skin = m.skin.as_ref().unwrap();
                    let lacking = skin.bone_names().filter(|b| own.bone(b).is_none()).count();
                    let kind = "other";
                    *own_kinds.entry(format!("{kind}, {} of {} bones not in the file", if lacking == 0 { "none".to_string() } else { "some".to_string() }, skin.bone_names().count())).or_default() += 1;
                    if own_examples.len() < 14 && kind == "other" {
                        own_examples.push(format!("{name} '{}' off by {own_shift:.2} ({lacking} bones not in file)", m.name));
                    }
                }
                let d = shift(&m.pose(&skeleton).positions, &m.positions);
                assert!(d.is_finite(), "{name}: '{}' posed to a non-finite position", m.name);
                if d > 0.01 {
                    moved += 1;
                    *by_shift.entry(format!("{:.1}", d)).or_default() += 1;
                    if examples.len() < 6 && !name.to_ascii_lowercase().contains("actors") {
                        examples.push(format!("{name} '{}' moves {d:.2}", m.name));
                    }
                }
            }
        }
        eprintln!("{skinned} skinned shapes: {own_off} don't come out as stored when posed on their own bones; {moved} move on the game's skeleton");
        let mut kinds: Vec<_> = own_kinds.into_iter().collect();
        kinds.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        for (k, n) in kinds.iter().take(6) {
            eprintln!("  not reproduced on own bones ({k}): {n}");
        }
        for e in &own_examples {
            eprintln!("    e.g. {e}");
        }
        let mut top: Vec<_> = by_shift.into_iter().collect();
        top.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        eprintln!("  most common moves (units): {:?}", &top[..top.len().min(8)]);
        for e in &examples {
            eprintln!("  e.g. {e}");
        }
        // Posed on its own bones a worn model comes out as stored, except effects and animated
        // attachments (about 5% on the GOG install); a bigger share means the maths regressed.
        assert!(skinned > 1000);
        assert!(own_off * 12 < skinned, "posing on a model's own bones should reproduce it: {own_off} of {skinned} don't");
    }
}
