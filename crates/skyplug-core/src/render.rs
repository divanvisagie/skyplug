//! A small software renderer for previewing models: it draws [`nif`]
//! meshes with their diffuse textures into an RGBA image, on the CPU, with no
//! window or GPU.
//!
//! It is for checking, not for matching the game. It shows shape, texture
//! mapping, colours, transparency and which file a texture came from. It
//! doesn't do the game's shading: no normal, glow or environment maps, no skin
//! or hair tint, no vertex colours, no shadows. The one thing it does take from
//! the shader is the shine: a Blinn-Phong highlight from a shader with the
//! specular flag, its strength read from the normal map's alpha (the game's
//! specular map), so a glossy material with no map shows as glossy here too.
//!
//! Orthographic camera, z-buffer, backface culling for single-sided
//! materials, alpha test and alpha blending as the mesh's `NiAlphaProperty`
//! says, and optional supersampling for smooth edges. The same input always
//! gives the same pixels, so output can be compared in tests.
//!
//! Skyrim's axes: Z is up and a character faces +Y. Azimuth 0 looks at the
//! front, 90 at the character's right side, 180 at the back.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;

use crate::assets::AssetResolver;
use crate::dds::{Dds, Rgba};
use crate::armour::BodySex;
use crate::nif::{self, Mesh, Nif, Skeleton};

/// Whether triangles wind counter-clockwise when seen from the front, as
/// Skyrim's do.
const FRONT_IS_CCW: bool = true;

/// The female body, hands and feet the game wears under armour, as game
/// paths: draw them with [`Model::merge_underlay`] for scale.
pub const FEMALE_BODY: [&str; 3] = [
    "meshes/actors/character/character assets/femalebody_1.nif",
    "meshes/actors/character/character assets/femalehands_1.nif",
    "meshes/actors/character/character assets/femalefeet_1.nif",
];

/// The male body, hands and feet, as [`FEMALE_BODY`].
pub const MALE_BODY: [&str; 3] = [
    "meshes/actors/character/character assets/malebody_1.nif",
    "meshes/actors/character/character assets/malehands_1.nif",
    "meshes/actors/character/character assets/malefeet_1.nif",
];

/// The game's female skeleton, which skinned models are posed on.
pub const FEMALE_SKELETON: &str = "meshes/actors/character/character assets female/skeleton_female.nif";

/// The game's male skeleton.
pub const MALE_SKELETON: &str = "meshes/actors/character/character assets/skeleton.nif";

impl BodySex {
    /// The body, hands and feet worn under armour, as game paths.
    pub fn body(self) -> &'static [&'static str; 3] {
        match self {
            BodySex::Female => &FEMALE_BODY,
            BodySex::Male => &MALE_BODY,
        }
    }

    /// The skeleton skinned models are posed on.
    pub fn skeleton(self) -> &'static str {
        match self {
            BodySex::Female => FEMALE_SKELETON,
            BodySex::Male => MALE_SKELETON,
        }
    }
}

/// What [`Model::pose`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PoseReport {
    /// Skinned meshes it could pose.
    pub posed: usize,
    /// How many of those moved by more than a hundredth of a unit.
    pub moved: usize,
    /// The largest distance any vertex moved, in game units.
    pub largest: f32,
}

/// `BSLightingShaderProperty`'s shader type for skin.
pub const SHADER_SKIN_TINT: u32 = 5;
/// Its shader type for a face.
pub const SHADER_FACE_TINT: u32 = 4;
/// Its shader type for hair, brows and beards.
const SHADER_HAIR_TINT: u32 = 6;

/// How a character's own colour changes a mesh's diffuse map. The colours are in the game's (gamma) space, and so
/// is the sum: a renderer that works in linear light has to go there and back.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tint {
    /// Skin of this tone, 0 to 1: `base² + 2 tone base (1 - base)`.
    Skin([f32; 3]),
    /// Hair of this colour, times 2 (1 leaves the map as it is), by the green of the vertex colour: `base * mix(1, colour, green)`.
    Hair([f32; 3]),
}

impl Tint {
    /// The tint of a skin tone as a save or a record has it.
    pub fn skin(rgb: [u8; 3]) -> Self {
        Tint::Skin(rgb.map(|c| f32::from(c) / 255.0))
    }

    /// The tint of a hair colour (`CLFM`). The game's own face models have the record's colour divided by 127.5.
    pub fn hair(rgb: [u8; 3]) -> Self {
        Tint::Hair(rgb.map(|c| f32::from(c) / 127.5))
    }
}

/// A decoded texture, RGBA8.
#[derive(Debug, Clone)]
pub struct Texture {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

impl From<Rgba> for Texture {
    fn from(i: Rgba) -> Self {
        Texture { width: i.width, height: i.height, pixels: i.pixels }
    }
}

impl Texture {
    /// A one-colour texture, for tests and fallbacks.
    pub fn solid(rgba: [u8; 4]) -> Self {
        Texture { width: 1, height: 1, pixels: rgba.to_vec() }
    }

    /// Bilinear sample at `(u, v)` with wrapping; `v` runs top to bottom.
    fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        let (w, h) = (self.width as i64, self.height as i64);
        let x = u * w as f32 - 0.5;
        let y = v * h as f32 - 0.5;
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let px = |ix: i64, iy: i64| -> [f32; 4] {
            let i = (iy.rem_euclid(h) * w + ix.rem_euclid(w)) as usize * 4;
            [self.pixels[i] as f32, self.pixels[i + 1] as f32, self.pixels[i + 2] as f32, self.pixels[i + 3] as f32]
        };
        let (x0, y0) = (x0 as i64, y0 as i64);
        let (a, b, c, d) = (px(x0, y0), px(x0 + 1, y0), px(x0, y0 + 1), px(x0 + 1, y0 + 1));
        let mut o = [0f32; 4];
        for k in 0..4 {
            o[k] = (a[k] * (1.0 - fx) + b[k] * fx) * (1.0 - fy) + (c[k] * (1.0 - fx) + d[k] * fx) * fy;
        }
        o
    }

    /// [`Self::sample`] at a place [`Self::change`] gives.
    pub(crate) fn sample_at(&self, (u, v): (f32, f32)) -> [f32; 4] {
        self.sample(u, v)
    }

    /// Change every pixel (channels 0 to 255) by where it is, as `(u, v)`, and what it was. The rows are shared out between threads.
    pub(crate) fn change(&mut self, to: impl Fn((f32, f32), [f32; 4]) -> [f32; 4] + Sync) {
        let (width, height) = (self.width.max(1), self.height);
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
        let rows = height.div_ceil(threads).max(1);
        let to = &to;
        std::thread::scope(|scope| {
            for (band, pixels) in self.pixels.chunks_mut(rows * width * 4).enumerate() {
                let mut work = move || {
                    for (i, px) in pixels.chunks_exact_mut(4).enumerate() {
                        let at = ((i % width) as f32 + 0.5, (band * rows + i / width) as f32 + 0.5);
                        let new = to((at.0 / width as f32, at.1 / height as f32), [px[0], px[1], px[2], px[3]].map(f32::from));
                        px.copy_from_slice(&new.map(|c| c.clamp(0.0, 255.0).round() as u8));
                    }
                };
                // A small texture isn't worth the threads.
                if width * height < 128 * 128 { work() } else { drop(scope.spawn(work)) }
            }
        });
    }

    /// This texture at another size.
    fn resized(&self, width: usize, height: usize) -> Texture {
        let mut out = Texture { width, height, pixels: vec![0; width * height * 4] };
        out.change(|at, _| self.sample_at(at));
        out
    }
}

/// Skin of this colour (0 to 1) given a tone, as the game's shader has it: see [`Tint::Skin`].
fn skin_colour(base: f32, tone: f32) -> f32 {
    base * base + 2.0 * tone * base * (1.0 - base)
}

/// What happened to one texture a mesh names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextureResult {
    /// The game would use `source` (see [`AssetResolver::describe`]); `hides`
    /// lists the other copies that lose to it.
    Found { source: String, hides: Vec<String> },
    /// Neither loose nor in any archive.
    Missing,
    /// Found but not readable as a texture, with why.
    Unreadable(String),
}

/// One texture reference of one mesh, for the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextureStatus {
    pub mesh: String,
    pub slot: usize,
    pub path: String,
    pub result: TextureResult,
}

#[derive(Debug, Clone)]
enum Diffuse {
    /// The mesh names no diffuse texture.
    None,
    /// It names one that couldn't be loaded; drawn magenta so it can't be missed.
    Broken,
    Texture(Arc<Texture>),
}

#[derive(Debug, Clone)]
struct ModelMesh {
    mesh: Mesh,
    diffuse: Diffuse,
    /// The normal map, loaded for a shiny mesh or when the model was loaded for shading ([`Model::load_shaded`]):
    /// its alpha is how much shine each point gets.
    normal_map: Option<Arc<Texture>>,
    /// Drawn behind anything else that's about as deep (see [`Options::garment_bias`]).
    underlay: bool,
    tint: Option<Tint>,
}

/// Decoded textures kept between model loads ([`Model::load_cached`]), by the path they were found at. Failures
/// are kept too, so a texture that can't be read is tried once.
#[derive(Default)]
pub struct TextureCache(HashMap<String, Result<Arc<Texture>, String>>);

impl TextureCache {
    /// How many textures (and failures) it holds.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

/// One mesh of a [`Model`] with what a renderer needs to draw it.
#[derive(Debug, Clone)]
pub struct Part<'a> {
    pub mesh: &'a Mesh,
    /// The diffuse map, or `None` when the mesh has none (draw it grey) or it couldn't be loaded
    /// (`diffuse_broken`; draw it magenta so it can't be missed).
    pub diffuse: Option<Arc<Texture>>,
    pub diffuse_broken: bool,
    /// The normal map, when loaded ([`Model::load_shaded`], or any shiny mesh's). Its alpha is the specular map.
    pub normal_map: Option<Arc<Texture>>,
    /// Bare skin bundled in an armour, or the installed body: drawn behind the clothes.
    pub underlay: bool,
    /// The character's colour on this mesh ([`Model::tint`]).
    pub tint: Option<Tint>,
}

/// Meshes with their textures loaded, ready to render.
#[derive(Debug, Clone, Default)]
pub struct Model {
    meshes: Vec<ModelMesh>,
    /// Every texture the meshes name, and where each came from.
    pub textures: Vec<TextureStatus>,
    /// Problems from reading the model, as [`nif::Nif::warnings`], plus texture problems.
    pub warnings: Vec<String>,
}

/// The game's female skeleton, read through `resolver`; `None` if the game has none.
pub fn load_skeleton(resolver: &AssetResolver) -> Option<Skeleton> {
    load_skeleton_for(resolver, BodySex::Female)
}

/// The game's skeleton for `sex`, read through `resolver`; `None` if the game has none.
pub fn load_skeleton_for(resolver: &AssetResolver, sex: BodySex) -> Option<Skeleton> {
    let bytes = resolver.read_asset(sex.skeleton()).ok()??;
    nif::parse(&bytes).ok().map(|n| Skeleton::from_nif(&n)).filter(|s| !s.is_empty())
}

/// A texture path as a model writes it, resolved the way the game does: a path without the
/// leading `textures\` folder (hair packs have some) is looked for under it. Returns the path
/// that was tried last, which is the one with the folder when that's what was found.
fn resolve_texture(resolver: &AssetResolver, path: &str) -> (String, Option<crate::assets::Resolved>) {
    if let Some(found) = resolver.resolve(path) {
        return (path.to_string(), Some(found));
    }
    let lower = path.replace('\\', "/").to_ascii_lowercase();
    if lower.starts_with("textures/") {
        return (path.to_string(), None);
    }
    // Some of the game's own plants still have the folder they were made in before it (`skyrimhd\build\pc\data\textures\...`).
    let with_folder = match lower.find("/textures/") {
        Some(at) => path[at + 1..].to_string(),
        None => format!("textures\\{path}"),
    };
    match resolver.resolve(&with_folder) {
        Some(found) => (with_folder, Some(found)),
        None => (path.to_string(), None),
    }
}

/// Decode a found texture at most about `max_texture_side` pixels on a side.
fn decode_texture(resolver: &AssetResolver, found: &crate::assets::Resolved, max_texture_side: usize) -> Result<Arc<Texture>, String> {
    resolver
        .read(&found.winner)
        .and_then(|b| {
            let d = Dds::parse(&b)?;
            d.decode(d.level_for(max_texture_side))
        })
        .map(|i| Arc::new(Texture::from(i)))
        .map_err(|e| format!("{e:#}"))
}

/// Find and decode the texture at `path`, and say what became of it, for a report on `mesh`.
pub(crate) fn load_texture(resolver: &AssetResolver, mesh: &str, path: &str, max_texture_side: usize) -> (Option<Arc<Texture>>, TextureStatus) {
    let (path, found) = resolve_texture(resolver, path);
    let (texture, result) = match found {
        None => (None, TextureResult::Missing),
        Some(found) => match decode_texture(resolver, &found, max_texture_side) {
            Ok(t) => {
                let hides = found.shadowed.iter().map(|s| resolver.describe(s)).collect();
                (Some(t), TextureResult::Found { source: resolver.describe(&found.winner), hides })
            }
            Err(e) => (None, TextureResult::Unreadable(e)),
        },
    };
    (texture, TextureStatus { mesh: mesh.to_string(), slot: nif::slot::DIFFUSE, path, result })
}

impl Model {
    /// Load the diffuse texture of each mesh of `nif` through `resolver`, at
    /// most about `max_texture_side` pixels on a side (so big textures decode
    /// at a smaller mip level), and report where every texture came from.
    pub fn load(resolver: &AssetResolver, nif: &Nif, max_texture_side: usize) -> Model {
        Self::load_impl(resolver, nif, max_texture_side, false)
    }

    /// Like [`Self::load`], and every mesh's normal map is decoded too (see [`Part::normal_map`]), for a
    /// renderer that shades with it. The CPU renderer doesn't need them, so [`Self::load`] skips them.
    pub fn load_shaded(resolver: &AssetResolver, nif: &Nif, max_texture_side: usize) -> Model {
        Self::load_impl(resolver, nif, max_texture_side, true)
    }

    fn load_impl(resolver: &AssetResolver, nif: &Nif, max_texture_side: usize, shaded: bool) -> Model {
        Self::load_with(resolver, nif, max_texture_side, shaded, &mut TextureCache::default())
    }

    /// Like [`Self::load`] (or [`Self::load_shaded`]), keeping each decoded texture in `cache`, so a texture that
    /// several models name (a hair pack's twenty styles share a handful) is found and decoded once. Use one cache
    /// for one `max_texture_side`.
    pub fn load_cached(resolver: &AssetResolver, nif: &Nif, max_texture_side: usize, shaded: bool, cache: &mut TextureCache) -> Model {
        Self::load_with(resolver, nif, max_texture_side, shaded, cache)
    }

    /// [`Self::from_asset`] with a [`TextureCache`].
    pub fn from_asset_cached(resolver: &AssetResolver, path: &str, max_texture_side: usize, shaded: bool, cache: &mut TextureCache) -> Result<Option<Model>> {
        let Some(bytes) = resolver.read_asset(path)? else { return Ok(None) };
        let nif = nif::parse(&bytes)?;
        Ok(Some(Model::load_with(resolver, &nif, max_texture_side, shaded, cache)))
    }

    fn load_with(resolver: &AssetResolver, nif: &Nif, max_texture_side: usize, shaded: bool, texture_cache: &mut TextureCache) -> Model {
        let mut model = Model { warnings: nif.warnings.clone(), ..Model::default() };
        let cache = &mut texture_cache.0;
        for mesh in nif.meshes.iter().filter(|m| !m.hidden) {
            let mut diffuse = Diffuse::None;
            let mut normal_map = None;
            for (slot, authored) in mesh.textures.iter().enumerate().filter(|(_, p)| !p.is_empty()) {
                let (path, found) = resolve_texture(resolver, authored);
                let result = match found {
                    None => {
                        if slot == nif::slot::DIFFUSE {
                            diffuse = Diffuse::Broken;
                        }
                        TextureResult::Missing
                    }
                    Some(found) => {
                        let source = TextureResult::Found {
                            source: resolver.describe(&found.winner),
                            hides: found.shadowed.iter().map(|s| resolver.describe(s)).collect(),
                        };
                        if slot == nif::slot::NORMAL && (mesh.specular.is_some() || shaded) {
                            // The CPU renderer reads only its alpha, as the shine's strength; a shaded load keeps it whole.
                            let loaded = cache.entry(found.path.clone()).or_insert_with(|| decode_texture(resolver, &found, max_texture_side));
                            if let Ok(t) = loaded {
                                normal_map = Some(t.clone());
                            }
                            source
                        } else if slot != nif::slot::DIFFUSE {
                            source
                        } else {
                            let loaded = cache.entry(found.path.clone()).or_insert_with(|| decode_texture(resolver, &found, max_texture_side));
                            match loaded {
                                Ok(t) => {
                                    diffuse = Diffuse::Texture(t.clone());
                                    source
                                }
                                Err(e) => {
                                    diffuse = Diffuse::Broken;
                                    model.warnings.push(format!("texture {authored}: {e}"));
                                    TextureResult::Unreadable(e.clone())
                                }
                            }
                        }
                    }
                };
                model.textures.push(TextureStatus { mesh: mesh.name.clone(), slot, path, result });
            }
            // Shapes with the skin-tint shader are bare skin: a body, hands or feet bundled in an
            // armour file. Treat them as the body underlay so clothes drawn over them show.
            let underlay = mesh.shader_type == Some(SHADER_SKIN_TINT);
            model.meshes.push(ModelMesh { mesh: mesh.clone(), diffuse, normal_map, underlay, tint: None });
        }
        model
    }

    /// Read the model at `path` (a game asset path) and load it. `None` if
    /// the game has no such file.
    pub fn from_asset_shaded(resolver: &AssetResolver, path: &str, max_texture_side: usize) -> Result<Option<Model>> {
        let Some(bytes) = resolver.read_asset(path)? else { return Ok(None) };
        let nif = nif::parse(&bytes)?;
        Ok(Some(Model::load_shaded(resolver, &nif, max_texture_side)))
    }

    /// Read the model at `path` (a game asset path) and load it. `None` if
    /// the game has no such file.
    pub fn from_asset(resolver: &AssetResolver, path: &str, max_texture_side: usize) -> Result<Option<Model>> {
        let Some(bytes) = resolver.read_asset(path)? else { return Ok(None) };
        let nif = nif::parse(&bytes)?;
        Ok(Some(Model::load(resolver, &nif, max_texture_side)))
    }

    /// A model from meshes and their diffuse textures, without a resolver.
    pub fn from_meshes(meshes: Vec<(Mesh, Option<Texture>)>) -> Model {
        let meshes = meshes
            .into_iter()
            .map(|(mesh, t)| ModelMesh { mesh, diffuse: t.map_or(Diffuse::None, |t| Diffuse::Texture(Arc::new(t))), normal_map: None, underlay: false, tint: None })
            .collect();
        Model { meshes, ..Model::default() }
    }

    /// Put `other`'s meshes and reports into this model.
    pub fn merge(&mut self, other: Model) {
        self.meshes.extend(other.meshes);
        self.textures.extend(other.textures);
        self.warnings.extend(other.warnings);
    }

    /// Like [`Self::merge`], but `other` is drawn as an underlay: the body under
    /// clothes. In the game, worn clothes hide the body they cover; here the
    /// body is drawn, but anything else within [`Options::garment_bias`] of it
    /// is drawn in front, so a garment lying slightly inside the body still shows.
    pub fn merge_underlay(&mut self, mut other: Model) {
        for m in &mut other.meshes {
            m.underlay = true;
        }
        self.merge(other);
    }

    /// Colour the meshes as a character's: skin and faces with the `skin` tone, hair and brows with the `hair` colour,
    /// by each mesh's shader type. The CPU renderer ([`render`]) doesn't draw it.
    pub fn tint(&mut self, skin: Option<Tint>, hair: Option<Tint>) {
        for m in &mut self.meshes {
            m.tint = match m.mesh.shader_type {
                Some(SHADER_SKIN_TINT | SHADER_FACE_TINT) => skin,
                Some(SHADER_HAIR_TINT) => hair,
                _ => None,
            };
        }
    }

    /// Paint the skin of mesh `index`: its tone (a colour for each place, from [`crate::paint::face_tone`]; `None` keeps the one
    /// [`Self::tint`] gave it) and then the overlays, the lowest first. They go into the mesh's own copy of its texture, so nothing has to
    /// be drawn twice: an overlay is lit as the skin under it is. A mesh with no texture to paint on is left as it is.
    pub fn paint(&mut self, index: usize, tone: Option<&Texture>, layers: &[crate::paint::Layer]) {
        let Some(m) = self.meshes.get_mut(index) else { return };
        let Diffuse::Texture(base) = &m.diffuse else { return };
        let flat = match m.tint {
            Some(Tint::Skin(c)) => Some(c),
            _ => None,
        };
        if tone.is_none() && layers.is_empty() {
            return;
        }
        let sizes = || std::iter::once((base.width, base.height)).chain(tone.map(|t| (t.width, t.height))).chain(layers.iter().map(|l| (l.texture.width, l.texture.height)));
        let (width, height) = (sizes().map(|s| s.0).max().unwrap_or(1), sizes().map(|s| s.1).max().unwrap_or(1));
        let mut skin = if (width, height) == (base.width, base.height) { Texture::clone(base) } else { base.resized(width, height) };
        skin.change(|at, px| {
            let tone = tone.map(|t| t.sample_at(at)).map(|t| [t[0], t[1], t[2]].map(|c| c / 255.0)).or(flat);
            let mut out = px;
            if let Some(tone) = tone {
                for k in 0..3 {
                    out[k] = skin_colour(px[k] / 255.0, tone[k]) * 255.0;
                }
            }
            for l in layers {
                let over = l.texture.sample_at(at);
                let alpha = over[3] / 255.0 * l.alpha;
                if alpha <= 0.0 {
                    continue;
                }
                for k in 0..3 {
                    let c = l.colour.map_or(over[k], |tone| skin_colour(over[k] / 255.0, f32::from(tone[k]) / 255.0) * 255.0);
                    out[k] += (c - out[k]) * alpha;
                }
            }
            out
        });
        m.diffuse = Diffuse::Texture(Arc::new(skin));
        m.tint = None;
    }

    /// Give mesh `index` a texture [`Self::paint`] made before of the same skin and paint, instead of working it out again.
    pub fn set_painted(&mut self, index: usize, painted: Arc<Texture>) {
        if let Some(m) = self.meshes.get_mut(index) {
            m.diffuse = Diffuse::Texture(painted);
            m.tint = None;
        }
    }

    /// Pose the skinned meshes on `skeleton`, as the game does: each vertex moves by the
    /// bones it's weighted to (see [`Mesh::pose`]). A model made on a skeleton that differs
    /// from the game's (a few mods' are shifted by a couple of units) comes out where it
    /// does in game. Meshes with no skin data are left as they are.
    pub fn pose(&mut self, skeleton: &Skeleton) -> PoseReport {
        let mut report = PoseReport::default();
        for m in &mut self.meshes {
            if m.mesh.skin.is_none() {
                continue;
            }
            let posed = m.mesh.pose(skeleton);
            let moved = m
                .mesh
                .positions
                .iter()
                .zip(&posed.positions)
                .map(|(a, b)| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt())
                .fold(0f32, f32::max);
            report.posed += 1;
            report.moved += usize::from(moved > 0.01);
            report.largest = report.largest.max(moved);
            m.mesh = posed;
        }
        report
    }

    /// Put the model where the game attaches it to the skeleton's node `node` (any case), like a
    /// weapon on its sheath node: every vertex moves by the node's transform. Returns `false`,
    /// leaving the model as it is, if the skeleton has no such node. Meshes skinned to bones
    /// are not moved by this; [`Self::pose`] places those.
    pub fn attach(&mut self, skeleton: &Skeleton, node: &str) -> bool {
        let Some(t) = skeleton.bone(node).copied() else { return false };
        for m in &mut self.meshes {
            if m.mesh.skin.is_some() {
                continue;
            }
            for p in &mut m.mesh.positions {
                *p = t.point(*p);
            }
            for n in &mut m.mesh.normals {
                *n = t.rotate(*n);
            }
        }
        true
    }

    /// What a renderer of its own needs to draw each mesh: the mesh, its diffuse and normal maps, and
    /// whether it is the body underlay. In draw order of the file; posed meshes are as [`Self::pose`] left them.
    pub fn parts(&self) -> Vec<Part<'_>> {
        self.meshes
            .iter()
            .map(|m| Part {
                mesh: &m.mesh,
                diffuse: match &m.diffuse {
                    Diffuse::Texture(t) => Some(t.clone()),
                    _ => None,
                },
                diffuse_broken: matches!(m.diffuse, Diffuse::Broken),
                normal_map: m.normal_map.clone(),
                underlay: m.underlay,
                tint: m.tint,
            })
            .collect()
    }

    /// Number of meshes, with those that aren't drawn ([`Mesh::no_shader`]).
    pub fn mesh_count(&self) -> usize {
        self.meshes.len()
    }

    /// Smallest box holding every vertex of the meshes that are drawn, or `None` if there are none.
    pub fn bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        let mut it = self.meshes.iter().filter(|m| !m.mesh.no_shader).flat_map(|m| m.mesh.positions.iter());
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

/// Where the camera looks from, in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    /// 0 is the front (the camera at +Y), 90 the character's right (+X), 180 the back.
    pub azimuth: f32,
    /// Degrees above the horizon.
    pub elevation: f32,
    /// 1 fits the whole model; larger zooms in.
    pub zoom: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Camera { azimuth: 0.0, elevation: 6.0, zoom: 1.0 }
    }
}

/// How to render.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub width: usize,
    pub height: usize,
    /// Render at this many times the size in each direction and average down (1 turns it off).
    pub supersample: usize,
    /// Background colour, straight alpha (use alpha 0 for a transparent one).
    pub background: [u8; 4],
    /// How far, in game units, an underlay (the body) is pushed back, so a
    /// garment lying slightly inside it is still drawn in front.
    pub garment_bias: f32,
}

impl Default for Options {
    fn default() -> Self {
        Options { width: 512, height: 512, supersample: 2, background: [38, 41, 50, 255], garment_bias: 4.0 }
    }
}

type V3 = [f32; 3];

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn norm(a: V3) -> V3 {
    let l = dot(a, a).sqrt();
    if l > 1e-12 { [a[0] / l, a[1] / l, a[2] / l] } else { [0.0, 0.0, 1.0] }
}
fn add_scaled(a: V3, b: V3, s: f32) -> V3 {
    [a[0] + b[0] * s, a[1] + b[1] * s, a[2] + b[2] * s]
}

/// The camera's frame and the model-to-pixel mapping.
struct View {
    center: V3,
    right: V3,
    up: V3,
    /// Toward the camera.
    toward: V3,
    scale: f32,
    w: f32,
    h: f32,
}

impl View {
    fn new(model: &Model, cam: &Camera, w: usize, h: usize) -> View {
        let (lo, hi) = model.bounds().unwrap_or(([-1.0; 3], [1.0; 3]));
        let center = [(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0, (lo[2] + hi[2]) / 2.0];
        let radius = (dot(sub(hi, lo), sub(hi, lo)).sqrt() / 2.0).max(1e-3);
        let (az, el) = (cam.azimuth.to_radians(), cam.elevation.to_radians());
        let toward = [az.sin() * el.cos(), az.cos() * el.cos(), el.sin()];
        let right = norm(cross([-toward[0], -toward[1], -toward[2]], [0.0, 0.0, 1.0]));
        let up = cross(right, [-toward[0], -toward[1], -toward[2]]);
        let scale = (w.min(h) as f32) / (2.0 * radius) * 0.96 * cam.zoom.max(0.01);
        View { center, right, up, toward, scale, w: w as f32, h: h as f32 }
    }

    /// Pixel x, pixel y, and depth (larger is nearer the camera).
    fn project(&self, p: V3) -> (f32, f32, f32) {
        let q = sub(p, self.center);
        (self.w / 2.0 + dot(q, self.right) * self.scale, self.h / 2.0 - dot(q, self.up) * self.scale, dot(q, self.toward))
    }
}

struct Frame {
    w: usize,
    h: usize,
    /// Straight-alpha RGBA, 0 to 255 as floats.
    color: Vec<[f32; 4]>,
    depth: Vec<f32>,
}

/// Draw `model` from `camera`.
pub fn render(model: &Model, camera: &Camera, opts: &Options) -> Rgba {
    let s = opts.supersample.max(1);
    let (w, h) = (opts.width.max(1) * s, opts.height.max(1) * s);
    let bg = opts.background.map(|c| c as f32);
    let mut f = Frame { w, h, color: vec![bg; w * h], depth: vec![f32::NEG_INFINITY; w * h] };
    let view = View::new(model, camera, w, h);

    // Opaque and alpha-tested meshes first, writing depth; then blended ones, far to near.
    let blended = |m: &ModelMesh| m.mesh.alpha.is_some_and(|a| a.blend);
    for m in model.meshes.iter().filter(|m| !blended(m)) {
        draw(&mut f, &view, m, true, opts.garment_bias);
    }
    let mut late: Vec<&ModelMesh> = model.meshes.iter().filter(|m| blended(m)).collect();
    let centroid_depth = |m: &ModelMesh| {
        let n = m.mesh.positions.len().max(1) as f32;
        m.mesh.positions.iter().map(|&p| view.project(p).2).sum::<f32>() / n
    };
    late.sort_by(|a, b| centroid_depth(a).total_cmp(&centroid_depth(b)));
    for m in late {
        draw(&mut f, &view, m, false, opts.garment_bias);
    }

    // Average s x s blocks down, weighting by alpha so transparent pixels don't darken edges.
    let (ow, oh) = (opts.width.max(1), opts.height.max(1));
    let mut pixels = vec![0u8; ow * oh * 4];
    let n = (s * s) as f32;
    for y in 0..oh {
        for x in 0..ow {
            let (mut r, mut g, mut b, mut a) = (0f32, 0f32, 0f32, 0f32);
            for sy in 0..s {
                for sx in 0..s {
                    let p = f.color[(y * s + sy) * w + x * s + sx];
                    let pa = p[3] / 255.0;
                    r += p[0] * pa;
                    g += p[1] * pa;
                    b += p[2] * pa;
                    a += pa;
                }
            }
            let o = (y * ow + x) * 4;
            if a > 0.0 {
                pixels[o] = (r / a).round().clamp(0.0, 255.0) as u8;
                pixels[o + 1] = (g / a).round().clamp(0.0, 255.0) as u8;
                pixels[o + 2] = (b / a).round().clamp(0.0, 255.0) as u8;
            }
            pixels[o + 3] = (a / n * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    Rgba { width: ow, height: oh, pixels }
}

fn draw(f: &mut Frame, view: &View, m: &ModelMesh, write_depth: bool, garment_bias: f32) {
    if m.mesh.no_shader {
        return;
    }
    let bias = if m.underlay { -garment_bias } else { 0.0 };
    let mesh = &m.mesh;
    let pos = &mesh.positions;
    let has_uv = mesh.uvs.len() == pos.len();
    let has_normals = mesh.normals.len() == pos.len();
    let (test, blend, threshold) = mesh.alpha.map_or((false, false, 0.0), |a| (a.test, a.blend, a.threshold as f32));
    // Light from above-left of the camera, plus an ambient floor.
    let light = norm(add_scaled(add_scaled(add_scaled([0.0; 3], view.right, -0.35), view.up, 0.55), view.toward, 0.8));

    for t in &mesh.triangles {
        let [ia, ib, ic] = [t[0] as usize, t[1] as usize, t[2] as usize];
        let (pa, pb, pc) = (pos[ia], pos[ib], pos[ic]);
        let face = cross(sub(pb, pa), sub(pc, pa));
        let facing = dot(face, view.toward);
        if facing == 0.0 {
            continue;
        }
        let front = (facing > 0.0) == FRONT_IS_CCW;
        if !front && !mesh.double_sided {
            continue;
        }
        let (a, b, c) = (view.project(pa), view.project(pb), view.project(pc));
        let area = (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
        let finite = [a.0, a.1, a.2, b.0, b.1, b.2, c.0, c.1, c.2].iter().all(|v| v.is_finite());
        if !finite || area.abs() < 1e-9 {
            continue;
        }
        let x0 = a.0.min(b.0).min(c.0).floor().max(0.0) as usize;
        let y0 = a.1.min(b.1).min(c.1).floor().max(0.0) as usize;
        let x1 = (a.0.max(b.0).max(c.0).ceil().max(0.0) as usize).min(f.w.saturating_sub(1));
        let y1 = (a.1.max(b.1).max(c.1).ceil().max(0.0) as usize).min(f.h.saturating_sub(1));
        // The side facing the camera, for lighting a back face of a double-sided mesh.
        let flip = if facing > 0.0 { 1.0 } else { -1.0 };
        let face_n = norm([face[0] * flip, face[1] * flip, face[2] * flip]);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let w0 = ((c.0 - b.0) * (py - b.1) - (c.1 - b.1) * (px - b.0)) / area;
                let w1 = ((a.0 - c.0) * (py - c.1) - (a.1 - c.1) * (px - c.0)) / area;
                let w2 = 1.0 - w0 - w1;
                if w0 < -1e-5 || w1 < -1e-5 || w2 < -1e-5 {
                    continue;
                }
                let z = w0 * a.2 + w1 * b.2 + w2 * c.2 + bias;
                let i = y * f.w + x;
                if z <= f.depth[i] {
                    continue;
                }
                let mut rgba = match &m.diffuse {
                    Diffuse::Texture(tex) if has_uv => {
                        let u = w0 * mesh.uvs[ia][0] + w1 * mesh.uvs[ib][0] + w2 * mesh.uvs[ic][0];
                        let v = w0 * mesh.uvs[ia][1] + w1 * mesh.uvs[ib][1] + w2 * mesh.uvs[ic][1];
                        tex.sample(u, v)
                    }
                    Diffuse::Texture(tex) => tex.sample(0.5, 0.5),
                    Diffuse::Broken => [255.0, 0.0, 255.0, 255.0],
                    Diffuse::None => [178.0, 178.0, 178.0, 255.0],
                };
                // Texture alpha matters only where the material asks for it.
                if test && rgba[3] <= threshold {
                    continue;
                }
                let alpha = if blend { rgba[3] / 255.0 } else { 1.0 };
                if alpha <= 0.0 {
                    continue;
                }
                let n = if has_normals {
                    let (na, nb, nc) = (mesh.normals[ia], mesh.normals[ib], mesh.normals[ic]);
                    let n = norm(std::array::from_fn(|k| w0 * na[k] + w1 * nb[k] + w2 * nc[k]));
                    [n[0] * flip, n[1] * flip, n[2] * flip]
                } else {
                    face_n
                };
                let lit = (0.42 + 0.68 * dot(n, light).max(0.0)).min(1.0);
                for ch in &mut rgba[..3] {
                    *ch *= lit;
                }
                // The shine of a shader with the specular flag: a Blinn-Phong highlight, scaled by the
                // normal map's alpha where there is one (the game's specular map) and by full where not.
                if let Some(sp) = mesh.specular {
                    let half = norm(add_scaled(light, view.toward, 1.0));
                    let spec_map = match &m.normal_map {
                        Some(t) if has_uv => {
                            let u = w0 * mesh.uvs[ia][0] + w1 * mesh.uvs[ib][0] + w2 * mesh.uvs[ic][0];
                            let v = w0 * mesh.uvs[ia][1] + w1 * mesh.uvs[ib][1] + w2 * mesh.uvs[ic][1];
                            t.sample(u, v)[3] / 255.0
                        }
                        _ => 1.0,
                    };
                    let shine = dot(n, half).max(0.0).powf(sp.glossiness.max(1.0)) * sp.strength * spec_map;
                    for (k, ch) in rgba[..3].iter_mut().enumerate() {
                        *ch = (*ch + shine * sp.color[k] * 255.0).min(255.0);
                    }
                }
                let dst = f.color[i];
                if alpha >= 1.0 {
                    f.color[i] = [rgba[0], rgba[1], rgba[2], 255.0];
                } else {
                    // Straight-alpha "over".
                    let da = dst[3] / 255.0;
                    let oa = alpha + da * (1.0 - alpha);
                    let mut o = [0f32; 4];
                    for k in 0..3 {
                        o[k] = (rgba[k] * alpha + dst[k] * da * (1.0 - alpha)) / oa;
                    }
                    o[3] = oa * 255.0;
                    f.color[i] = o;
                }
                if write_depth && alpha >= 1.0 {
                    f.depth[i] = z;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nif::Alpha;

    /// A triangle in the XZ plane facing +Y (front), wound counter-clockwise from there.
    fn skeleton_with(name: &str, t: crate::nif::Transform) -> Skeleton {
        Skeleton::from_bones([(name.to_string(), t)])
    }

    fn tri(y: f32) -> Mesh {
        Mesh {
            name: "t".into(),
            positions: vec![[-1.0, y, -1.0], [1.0, y, -1.0], [0.0, y, 1.0]],
            // Seen from +Y looking toward -Y, screen right is -X, so this order is counter-clockwise.
            triangles: vec![[0, 2, 1]],
            ..Mesh::default()
        }
    }

    fn opts() -> Options {
        Options { width: 33, height: 33, supersample: 1, background: [0, 0, 0, 255], garment_bias: 1.5 }
    }

    fn px(img: &Rgba, x: usize, y: usize) -> [u8; 4] {
        let i = (y * img.width + x) * 4;
        img.pixels[i..i + 4].try_into().unwrap()
    }

    fn front() -> Camera {
        Camera { azimuth: 0.0, elevation: 0.0, zoom: 1.0 }
    }

    /// Colour with the lighting factor divided out is awkward; compare the dominant channel instead.
    fn is_reddish(p: [u8; 4]) -> bool {
        p[0] > 100 && p[1] < 40 && p[2] < 40
    }

    #[test]
    fn a_mesh_with_no_shader_is_kept_but_not_drawn() {
        let mut collision = tri(0.0);
        collision.no_shader = true;
        collision.positions.iter_mut().for_each(|p| p[0] += 500.0);
        let seen = Model::from_meshes(vec![(tri(0.0), Some(Texture::solid([255, 0, 0, 255])))]);
        let both = Model::from_meshes(vec![(tri(0.0), Some(Texture::solid([255, 0, 0, 255]))), (collision.clone(), None)]);
        assert_eq!(both.mesh_count(), 2, "it is there to be moved with the rest");
        assert_eq!(both.bounds(), seen.bounds(), "and the picture isn't framed for it");
        let options = Options::default();
        assert_eq!(render(&both, &Camera::default(), &options).pixels, render(&seen, &Camera::default(), &options).pixels);
        assert_eq!(Model::from_meshes(vec![(collision, None)]).bounds(), None);
    }

    #[test]
    fn draws_a_textured_triangle_and_leaves_the_background() {
        let m = Model::from_meshes(vec![(tri(0.0), Some(Texture::solid([255, 0, 0, 255])))]);
        let img = render(&m, &front(), &opts());
        assert!(is_reddish(px(&img, 16, 20)), "{:?}", px(&img, 16, 20));
        assert_eq!(px(&img, 1, 1), [0, 0, 0, 255]);
        assert_eq!((img.width, img.height), (33, 33));
    }

    #[test]
    fn back_faces_are_culled_unless_double_sided() {
        let mut m = tri(0.0);
        let model = |m: &Mesh| Model::from_meshes(vec![(m.clone(), Some(Texture::solid([255, 0, 0, 255])))]);
        let behind = Camera { azimuth: 180.0, ..front() };
        assert_eq!(px(&render(&model(&m), &behind, &opts()), 16, 20), [0, 0, 0, 255], "seen from behind: culled");
        m.double_sided = true;
        assert!(is_reddish(px(&render(&model(&m), &behind, &opts()), 16, 20)));
    }

    #[test]
    fn nearer_triangle_wins_from_each_side() {
        let (mut near, mut far) = (tri(1.0), tri(-1.0));
        near.double_sided = true;
        far.double_sided = true;
        let m = Model::from_meshes(vec![(far, Some(Texture::solid([0, 0, 255, 255]))), (near, Some(Texture::solid([255, 0, 0, 255])))]);
        // From the front (camera at +Y) the y = +1 triangle is nearer.
        assert!(is_reddish(px(&render(&m, &front(), &opts()), 16, 20)));
        let back = render(&m, &Camera { azimuth: 180.0, ..front() }, &opts());
        let p = px(&back, 16, 20);
        assert!(p[2] > 100 && p[0] < 40, "{p:?}");
    }

    #[test]
    fn an_underlay_loses_to_a_garment_just_behind_it_but_not_to_one_far_behind() {
        let red = || Some(Texture::solid([255, 0, 0, 255]));
        let blue = || Some(Texture::solid([0, 0, 255, 255]));
        // Body at y = 0.0 (nearer the camera), garment at y = -1.0 (behind it by 1 unit, under the 1.5 bias).
        let mut body = Model::from_meshes(vec![(tri(0.0), blue())]);
        let mut garment = tri(-1.0);
        garment.double_sided = true;
        let mut m = Model::from_meshes(vec![(garment, red())]);
        m.merge_underlay(std::mem::take(&mut body));
        assert!(is_reddish(px(&render(&m, &front(), &opts()), 16, 20)), "garment shows through the body");
        // Garment 3 units behind: now the body hides it.
        let mut far = tri(-3.0);
        far.double_sided = true;
        let mut m = Model::from_meshes(vec![(far, red())]);
        m.merge_underlay(Model::from_meshes(vec![(tri(0.0), blue())]));
        let p = px(&render(&m, &front(), &opts()), 16, 20);
        assert!(p[2] > 100 && p[0] < 40, "{p:?}");
    }

    #[test]
    fn a_texture_path_without_the_textures_folder_is_found_under_it() {
        let dir = crate::bsa::tests::temp_dir("render_texture_prefix");
        std::fs::create_dir_all(dir.join("textures/Pack")).unwrap();
        std::fs::write(dir.join("textures/Pack/Hair.dds"), crate::dds::tests::make_bgra(4, 4, [20, 30, 200, 255])).unwrap();
        let resolver = AssetResolver::new(&dir, []);
        let mut with = tri(0.0);
        with.textures = vec!["textures\\pack\\hair.dds".into()];
        let mut without = tri(0.0);
        without.textures = vec!["pack\\hair.dds".into()];
        let mut nowhere = tri(0.0);
        nowhere.textures = vec!["pack\\gone.dds".into()];
        let mut left_over = tri(0.0);
        left_over.textures = vec!["skyrimhd\\build\\pc\\data\\textures\\pack\\hair.dds".into()];
        let model = Model::load(&resolver, &Nif { meshes: vec![with, without, nowhere, left_over], ..Nif::default() }, 256);
        let result = |i: usize| &model.textures[i].result;
        assert!(matches!(result(0), TextureResult::Found { .. }));
        assert!(matches!(result(1), TextureResult::Found { .. }), "{:?}", result(1));
        assert_eq!(model.textures[1].path, "textures\\pack\\hair.dds", "reported with the folder it was found under");
        assert!(matches!(model.meshes[1].diffuse, Diffuse::Texture(_)), "and drawn with it");
        assert_eq!(*result(2), TextureResult::Missing);
        assert_eq!(model.textures[2].path, "pack\\gone.dds", "a missing one is reported as written");
        assert!(matches!(result(3), TextureResult::Found { .. }), "the folder it was made in is left out: {:?}", result(3));
    }

    #[test]
    fn paint_covers_the_skin_in_layers_and_takes_the_tones_place() {
        let mut skin = tri(0.0);
        skin.shader_type = Some(SHADER_SKIN_TINT);
        let model = || {
            let mut m = Model::from_meshes(vec![(skin.clone(), Some(Texture::solid([128, 128, 128, 255])))]);
            m.tint(Some(Tint::skin([255, 0, 0])), None);
            m
        };
        let layer = |rgba, colour, alpha| crate::paint::Layer { texture: Arc::new(Texture::solid(rgba)), colour, alpha };
        let first = |m: &Model| {
            let part = &m.parts()[0];
            let px = &part.diffuse.as_ref().unwrap().pixels;
            ([px[0], px[1], px[2], px[3]], part.tint)
        };
        let mut m = model();
        m.paint(0, None, &[]);
        assert_eq!(first(&m), ([128, 128, 128, 255], Some(Tint::skin([255, 0, 0]))), "nothing to paint changes nothing");
        // A clear layer leaves the skin in its tone; a half-clear one is mixed with it; one with a colour is tinted as skin is.
        m.paint(0, None, &[layer([9, 9, 9, 0], None, 1.0)]);
        assert_eq!(first(&m), ([192, 64, 64, 255], None));
        let mut m = model();
        m.paint(0, None, &[layer([0, 0, 0, 255], None, 0.5)]);
        assert_eq!(first(&m).0, [96, 32, 32, 255]);
        let mut m = model();
        m.paint(0, None, &[layer([0, 0, 0, 255], None, 1.0), layer([128, 128, 128, 255], Some([0, 0, 255]), 1.0)]);
        assert_eq!(first(&m).0, [64, 64, 192, 255], "the higher layer is on top");
        let mut m = model();
        m.paint(0, Some(&Texture::solid([0, 255, 0, 255])), &[]);
        assert_eq!(first(&m).0, [64, 192, 64, 255], "a tone for each place takes the flat one's");
    }

    #[test]
    fn a_shiny_mesh_gets_a_highlight_and_a_dull_one_does_not() {
        let grey = || Some(Texture::solid([100, 100, 100, 255]));
        let dull = Model::from_meshes(vec![(tri(0.0), grey())]);
        let mut shiny = tri(0.0);
        shiny.specular = Some(crate::nif::Specular { color: [1.0; 3], strength: 1.0, glossiness: 1.0 });
        let shiny = Model::from_meshes(vec![(shiny, grey())]);
        let (a, b) = (px(&render(&dull, &front(), &opts()), 16, 20), px(&render(&shiny, &front(), &opts()), 16, 20));
        assert!(b[0] > a[0] + 20, "dull {a:?}, shiny {b:?}");
    }

    #[test]
    fn no_strength_no_shine() {
        let mut flat = tri(0.0);
        flat.specular = Some(crate::nif::Specular { color: [1.0; 3], strength: 0.0, glossiness: 1.0 });
        let dull = Model::from_meshes(vec![(tri(0.0), Some(Texture::solid([100, 100, 100, 255])))]);
        let flat = Model::from_meshes(vec![(flat, Some(Texture::solid([100, 100, 100, 255])))]);
        assert_eq!(px(&render(&dull, &front(), &opts()), 16, 20), px(&render(&flat, &front(), &opts()), 16, 20));
    }

    #[test]
    fn a_texture_cache_decodes_a_shared_texture_once_across_models() {
        let dir = crate::bsa::tests::temp_dir("render_texture_cache");
        std::fs::create_dir_all(dir.join("textures/Pack")).unwrap();
        std::fs::write(dir.join("textures/Pack/Hair.dds"), crate::dds::tests::make_bgra(4, 4, [20, 30, 200, 255])).unwrap();
        let resolver = AssetResolver::new(&dir, []);
        let mut mesh = tri(0.0);
        mesh.textures = vec!["textures\\pack\\hair.dds".into()];
        let nif = Nif { meshes: vec![mesh], ..Nif::default() };
        let mut cache = TextureCache::default();
        let a = Model::load_cached(&resolver, &nif, 256, false, &mut cache);
        let b = Model::load_cached(&resolver, &nif, 256, false, &mut cache);
        assert_eq!(cache.len(), 1, "one texture, however many models name it");
        let (pa, pb) = (a.parts(), b.parts());
        assert!(Arc::ptr_eq(pa[0].diffuse.as_ref().unwrap(), pb[0].diffuse.as_ref().unwrap()), "the same decoded texture");
        cache.clear();
        assert!(cache.is_empty());
    }

    #[test]
    fn skin_shaded_shapes_are_treated_as_the_body_underlay() {
        let resolver = AssetResolver::new(std::env::temp_dir().join("skyplug_no_such_data"), []);
        let (mut skin, mut cloth) = (tri(0.0), tri(0.0));
        skin.shader_type = Some(SHADER_SKIN_TINT);
        cloth.shader_type = Some(0);
        let model = Model::load(&resolver, &Nif { meshes: vec![skin, cloth], ..Nif::default() }, 256);
        assert!(model.meshes[0].underlay && !model.meshes[1].underlay);
    }

    #[test]
    fn a_model_attaches_to_a_skeleton_node_and_is_moved_by_it() {
        use crate::nif::Transform;
        let skeleton = Skeleton::from_nif(&Nif::default());
        let mut model = Model::from_meshes(vec![(tri(0.0), None)]);
        // No such node: left where it is.
        assert!(!model.attach(&skeleton, "WeaponDagger"));
        let before = model.meshes[0].mesh.positions.clone();
        assert_eq!(model.meshes[0].mesh.positions, before);

        // A node 10 up and turned a quarter about Z: points move by it, in any case of the name.
        let node = Transform { t: [0.0, 0.0, 10.0], r: [[0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]], s: 1.0 };
        let skeleton = skeleton_with("WeaponDagger", node);
        assert!(model.attach(&skeleton, "weapondagger"));
        for (p, q) in model.meshes[0].mesh.positions.iter().zip(&before) {
            assert_eq!(*p, node.point(*q));
        }
    }

    #[test]
    fn alpha_test_cuts_out_and_alpha_blend_mixes() {
        let mut m = tri(0.0);
        m.alpha = Some(Alpha { blend: false, test: true, threshold: 128 });
        let clear = Texture::solid([255, 0, 0, 100]);
        assert_eq!(px(&render(&Model::from_meshes(vec![(m.clone(), Some(clear))]), &front(), &opts()), 16, 20), [0, 0, 0, 255]);
        let solid = Texture::solid([255, 0, 0, 200]);
        assert!(is_reddish(px(&render(&Model::from_meshes(vec![(m.clone(), Some(solid))]), &front(), &opts()), 16, 20)));

        m.alpha = Some(Alpha { blend: true, test: false, threshold: 0 });
        let half = Texture::solid([255, 0, 0, 128]);
        let p = px(&render(&Model::from_meshes(vec![(m, Some(half))]), &front(), &opts()), 16, 20);
        // About half red over black.
        assert!(p[0] > 40 && p[0] < 140 && p[1] < 10, "{p:?}");
    }

    #[test]
    fn texture_coordinates_pick_the_texel() {
        // A 2x1 texture, red then blue; the triangle's UVs span u from 0 to 1.
        let tex = Texture { width: 2, height: 1, pixels: vec![255, 0, 0, 255, 0, 0, 255, 255] };
        let mut m = Mesh {
            positions: vec![[-1.0, 0.0, -1.0], [1.0, 0.0, -1.0], [-1.0, 0.0, 1.0], [1.0, 0.0, 1.0]],
            triangles: vec![[0, 2, 1], [1, 2, 3]],
            ..Mesh::default()
        };
        // Screen right is -X from the front, so x = +1 (u = 0, red) is on the left of the image.
        m.uvs = vec![[1.0, 1.0], [0.0, 1.0], [1.0, 0.0], [0.0, 0.0]];
        let img = render(&Model::from_meshes(vec![(m, Some(tex))]), &front(), &Options { supersample: 1, ..opts() });
        let (left, right) = (px(&img, 10, 16), px(&img, 22, 16)); // the texel centres
        assert!(is_reddish(left), "left should be red: {left:?}");
        assert!(right[2] > 100 && right[0] < 40, "right should be blue: {right:?}");
    }

    #[test]
    fn missing_textures_show_as_magenta_and_no_texture_as_grey() {
        let mut m = Model::from_meshes(vec![(tri(0.0), None)]);
        let grey = px(&render(&m, &front(), &opts()), 16, 20);
        assert!(grey[0] > 60 && grey[0].abs_diff(grey[1]) < 3 && grey[1].abs_diff(grey[2]) < 3, "{grey:?}");
        m.meshes[0].diffuse = Diffuse::Broken;
        let p = px(&render(&m, &front(), &opts()), 16, 20);
        assert!(p[0] > 100 && p[1] < 10 && p[2] > 100, "{p:?}");
    }

    #[test]
    fn supersampling_smooths_edges_and_transparent_background_stays_transparent() {
        let m = Model::from_meshes(vec![(tri(0.0), Some(Texture::solid([255, 255, 255, 255])))]);
        let clear = Options { background: [0, 0, 0, 0], ..opts() };
        let img = render(&m, &front(), &Options { supersample: 3, ..clear });
        assert_eq!(px(&img, 1, 1)[3], 0, "background is transparent");
        assert_eq!(px(&img, 16, 20)[3], 255);
        // Somewhere along the slanted edge a pixel is partly covered.
        assert!(img.pixels.chunks_exact(4).any(|p| p[3] > 0 && p[3] < 255));
    }

    #[test]
    fn empty_models_and_degenerate_input_do_not_panic() {
        let empty = Model::default();
        let img = render(&empty, &Camera::default(), &opts());
        assert_eq!(px(&img, 5, 5), [0, 0, 0, 255]);
        // Collapsed triangle, NaN positions, a 0-size request.
        let mut m = tri(0.0);
        m.positions[1] = m.positions[0];
        let mut n = tri(0.0);
        n.positions[0] = [f32::NAN, 0.0, 0.0];
        let _ = render(&Model::from_meshes(vec![(m, None), (n, None)]), &Camera::default(), &opts());
        let _ = render(&Model::from_meshes(vec![(tri(0.0), None)]), &Camera::default(), &Options { width: 0, height: 0, ..opts() });
    }

    #[test]
    fn rendering_is_deterministic() {
        let m = Model::from_meshes(vec![(tri(0.0), Some(Texture::solid([10, 200, 90, 255])))]);
        let cam = Camera { azimuth: 33.0, elevation: 12.0, zoom: 1.2 };
        let o = Options { supersample: 2, ..opts() };
        assert_eq!(render(&m, &cam, &o), render(&m, &cam, &o));
    }

    #[test]
    fn load_reports_where_textures_come_from() {
        use crate::bsa::tests::{build, temp_dir};
        let data = temp_dir("render_load").join("Data");
        std::fs::create_dir_all(data.join("textures")).unwrap();
        let dds = crate::dds::tests::make_bgra(2, 2, [0, 0, 255, 255]); // B, G, R, A: red
        std::fs::write(data.join("textures/Loose.dds"), &dds).unwrap();
        std::fs::write(data.join("a.bsa"), build(&[("textures", "loose.dds", &dds, false), ("textures", "packed.dds", &dds, false)], false, false)).unwrap();
        let resolver = AssetResolver::new(&data, [data.join("a.bsa")]);

        let mut mesh = tri(0.0);
        mesh.textures = vec!["textures\\Loose.dds".into(), "textures\\nothere_n.dds".into()];
        let mut second = tri(0.0);
        second.name = "second".into();
        second.textures = vec!["textures\\packed.dds".into()];
        let mut third = tri(0.0);
        third.name = "third".into();
        third.textures = vec!["textures\\gone.dds".into()];
        let nif = Nif { meshes: vec![mesh, second, third], ..Nif::default() };
        let model = Model::load(&resolver, &nif, 1024);

        let by = |name: &str, slot: usize| model.textures.iter().find(|t| t.mesh == name && t.slot == slot).unwrap().result.clone();
        assert_eq!(by("t", 0), TextureResult::Found { source: "loose: textures/Loose.dds".into(), hides: vec!["a.bsa".into()] });
        assert_eq!(by("t", 1), TextureResult::Missing);
        assert_eq!(by("second", 0), TextureResult::Found { source: "a.bsa".into(), hides: vec![] });
        assert_eq!(by("third", 0), TextureResult::Missing);
        // The three triangles overlap; the first drawn wins, and it has the red loose texture.
        let img = render(&model, &front(), &opts());
        assert!(is_reddish(px(&img, 16, 20)), "{:?}", px(&img, 16, 20));
        assert_eq!(model.mesh_count(), 3);
    }

    /// Read-only: render a sample of every model in a real install (loose and
    /// in archives) with its textures. Skipped unless `SKYPLUG_TEST_GAME_DIR`
    /// is set (see the crate README). Checks nothing panics and counts what
    /// came out.
    #[test]
    fn real_install_renders() {
        use crate::GamePaths;
        use crate::steam::{DEFAULT_APPID, GameInstall};
        let Some(dir) = std::env::var_os("SKYPLUG_TEST_GAME_DIR") else {
            eprintln!("SKYPLUG_TEST_GAME_DIR not set; skipping");
            return;
        };
        let prefix = std::env::var_os("SKYPLUG_TEST_PREFIX").map(std::path::PathBuf::from);
        let paths = GamePaths::new(&GameInstall::new(std::path::PathBuf::from(dir), prefix).unwrap(), DEFAULT_APPID);
        let resolver = paths.asset_resolver().unwrap();

        // Every 20th model, from archives and from loose files.
        let mut names: Vec<String> = vec![];
        for a in resolver.archives() {
            names.extend(a.entries().iter().filter(|e| e.path.to_ascii_lowercase().ends_with(".nif")).map(|e| e.path.clone()));
        }
        fn walk(dir: &std::path::Path, root: &std::path::Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, root, out);
                } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("nif")) {
                    out.push(p.strip_prefix(root).unwrap().to_string_lossy().into_owned());
                }
            }
        }
        walk(&paths.data_dir, &paths.data_dir, &mut names);
        names.sort();
        names.dedup();
        let opts = Options { width: 96, height: 96, supersample: 1, ..Options::default() };
        let (mut rendered, mut blank, mut skipped, mut tex_ok, mut tex_missing, mut tex_bad) = (0, 0, 0, 0, 0, 0);
        for name in names.iter().step_by(20) {
            let Ok(Some(model)) = Model::from_asset(&resolver, name, 128) else {
                skipped += 1; // LE, or a file that isn't a model
                continue;
            };
            for t in &model.textures {
                match t.result {
                    TextureResult::Found { .. } => tex_ok += 1,
                    TextureResult::Missing => tex_missing += 1,
                    TextureResult::Unreadable(_) => tex_bad += 1,
                }
            }
            if model.mesh_count() == 0 {
                skipped += 1;
                continue;
            }
            let img = render(&model, &Camera { azimuth: 35.0, ..Camera::default() }, &opts);
            rendered += 1;
            if img.pixels.chunks_exact(4).all(|p| p == opts.background) {
                blank += 1;
                eprintln!("  blank: {name} ({} meshes)", model.mesh_count());
            }
        }
        eprintln!("{} sampled: {rendered} rendered ({blank} blank), {skipped} not drawable; textures: {tex_ok} found, {tex_missing} missing, {tex_bad} unreadable", names.len().div_ceil(20));
        assert!(rendered > 100);
        assert!(blank * 20 < rendered, "too many blank renders: {blank} of {rendered}");
        assert_eq!(tex_bad, 0);
    }

    #[test]
    fn each_sex_has_its_own_body_and_skeleton() {
        assert_eq!(BodySex::Female.body(), &FEMALE_BODY);
        assert_eq!(BodySex::Male.body(), &MALE_BODY);
        assert!(BodySex::Female.skeleton().contains("female"));
        assert!(!BodySex::Male.skeleton().contains("female"));
        assert!(MALE_BODY.iter().all(|p| p.contains("male") && !p.contains("female")));
    }
}
