//! What is painted on the player's skin: the game's own face paint, and RaceMenu's body paint.
//!
//! **Face paint** (makeup, warpaint, dirt) is a list of tint layers in the save, in the player's own change form: the number of a mask
//! in the race's list ([`crate::armour::ArmourCatalog::face_choices`]), a colour and a strength. The game mixes them into one texture
//! that colours the face in place of the plain skin tone; [`face_tone`] does the same.
//!
//! **Body paint** is RaceMenu's "overlays": extra copies of the skin, each with a see-through texture, on the body, hands, feet and
//! face. RaceMenu keeps them in the `.skse` file beside the save. The layout is that of its source (`OverrideInterface.cpp` and
//! `OverrideVariant.cpp` in `expired6978/SKSE64Plugins`). [`with_overlays`] makes that file again with other body paint, and
//! [`read_layer_counts`] says how many layers the install has. The designs to pick from are in [`crate::paintpacks`].

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};

use crate::assets::AssetResolver;
use crate::outfit::find_change_form;
use crate::render::{Texture, TextureStatus, load_texture};
use crate::saves::{open, read_bytes, read_u16, read_u32, read_wstring};

/// The player's own reference, and the kind of change form (an `ACHR`) it has.
const PLAYER: u32 = 0x14;
const ACHR: u8 = 1;
/// Bytes of one tint layer in a save: the mask's number, the colour (4 bytes) and the strength.
const TINT_SIZE: usize = 10;
/// More layers than any race has; more means the bytes aren't a list of them.
const MAX_TINTS: usize = 512;
/// The weakest a layer that shows can be; the game's sliders go in steps of a hundredth.
const MIN_STRENGTH: f32 = 0.001;
/// The global data block that holds the scripts' variables, and the marks its values start with.
const PAPYRUS: u32 = 1001;
const PAPYRUS_STRING: u8 = 2;
/// RaceMenu's keys for what an overlay changes.
const KEY_TINT: u16 = 7;
const KEY_ALPHA: u16 = 8;
const KEY_TEXTURE: u16 = 9;
/// The texture an overlay that isn't used has; it is clear.
const UNUSED: &str = "overlays/default.dds";

/// One layer of the game's face paint, as the save has it.
#[derive(Debug, Clone, PartialEq)]
pub struct TintLayer {
    /// The mask's number in the race's list.
    pub index: u16,
    pub colour: [u8; 3],
    /// 0 to 1.
    pub strength: f32,
    /// The mask RaceMenu put in place of the race's own, if it says.
    pub texture: Option<String>,
}

/// A tint layer ready to draw: its mask, its colour, and how strong it is.
#[derive(Debug, Clone, PartialEq)]
pub struct TintMask {
    pub path: String,
    pub colour: [u8; 3],
    pub strength: f32,
    /// It is the skin tone over the whole face, as many of the game's characters have it: it takes the tone, not its own colour.
    pub skin: bool,
}

/// The part of the skin an overlay is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Area {
    Body,
    Hands,
    Feet,
    Face,
}

impl Area {
    pub const ALL: [Area; 4] = [Area::Body, Area::Hands, Area::Feet, Area::Face];

    /// RaceMenu's name for it, in the names of its nodes and the sections of its settings.
    pub fn name(self) -> &'static str {
        match self {
            Area::Body => "Body",
            Area::Hands => "Hands",
            Area::Feet => "Feet",
            Area::Face => "Face",
        }
    }
}

/// How many layers of paint RaceMenu gives each area, in the order of [`Area::ALL`], from `skee64.ini` in the install's `Data`.
/// `None` if there is no such file, so no RaceMenu. A number the file doesn't give is RaceMenu's own default, 3.
pub fn read_layer_counts(data_dir: &Path) -> Option<[u32; 4]> {
    let bytes = std::fs::read(data_dir.join("SKSE/Plugins/skee64.ini")).ok()?;
    Some(layer_counts(&String::from_utf8_lossy(&bytes)))
}

fn layer_counts(ini: &str) -> [u32; 4] {
    let mut counts = [3; 4];
    let mut area = None;
    for line in ini.lines() {
        let line = line.split(';').next().unwrap_or("").trim();
        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            area = Area::ALL.iter().position(|a| section.eq_ignore_ascii_case(&format!("Overlays/{}", a.name())));
        } else if let (Some(area), Some((key, value))) = (area, line.split_once('=')) {
            if let Some(n) = value.trim().parse::<u32>().ok().filter(|_| key.trim().eq_ignore_ascii_case("iNumOverlays")) {
                counts[area] = n.min(0x7F);
            }
        }
    }
    counts
}

/// One RaceMenu overlay in use.
#[derive(Debug, Clone, PartialEq)]
pub struct Overlay {
    pub area: Area,
    /// Its place among the area's overlays; a higher one is on top.
    pub layer: u32,
    pub texture: String,
    /// The colour the texture is tinted with, as skin is; `None` draws it as it is.
    pub colour: Option<[u8; 3]>,
    /// 0 to 1.
    pub alpha: f32,
}

/// The player's face paint in a save: the layers that show, in the order they are drawn. `skin` is the tone from
/// [`crate::face::Face`], which is always one of the layers, and is what the list is found by. Empty if the save has no list
/// (a character never changed from the race's preset has none).
pub fn read_tints_from_file(path: &Path, skin: [u8; 3]) -> Result<Vec<TintLayer>> {
    let buf = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    tints(&buf, skin).with_context(|| path.display().to_string())
}

/// [`read_tints_from_file`] for a save held in memory.
pub fn tints(buf: &[u8], skin: [u8; 3]) -> Result<Vec<TintLayer>> {
    let (_, found) = find_change_form(buf, ACHR, PLAYER)?;
    let Some(mut layers) = found.and_then(|(_, data)| find_tints(&data, skin)) else { return Ok(Vec::new()) };
    // Without RaceMenu there are no names, and the race's own masks are the ones.
    if let Some(names) = script_masks(&open(buf)?.body, layers.len()) {
        for (layer, name) in layers.iter_mut().zip(names) {
            layer.texture = Some(name);
        }
    }
    layers.retain(|l| l.strength > 0.0);
    Ok(layers)
}

/// The longest run of bytes that reads as a list of tint layers with the skin tone among them.
fn find_tints(b: &[u8], skin: [u8; 3]) -> Option<Vec<TintLayer>> {
    let lists = (0..b.len().saturating_sub(4)).filter_map(|start| tint_list(b, start));
    lists.filter(|l| l.iter().any(|t| t.colour == skin && t.strength > 0.0)).max_by_key(Vec::len)
}

fn tint_list(b: &[u8], start: usize) -> Option<Vec<TintLayer>> {
    let count = u32::from_le_bytes(b.get(start..start + 4)?.try_into().ok()?) as usize;
    if !(1..=MAX_TINTS).contains(&count) {
        return None;
    }
    let mut out: Vec<TintLayer> = Vec::with_capacity(count);
    for t in b.get(start + 4..start + 4 + count * TINT_SIZE)?.chunks_exact(TINT_SIZE) {
        let index = u16::from_le_bytes([t[0], t[1]]);
        let strength = f32::from_le_bytes([t[6], t[7], t[8], t[9]]);
        // Other bytes read as a decimal are mostly far too small to be a strength. The colour's fourth byte is all or nothing.
        let sound = strength == 0.0 || (MIN_STRENGTH..=1.0).contains(&strength);
        if !sound || !matches!(t[5], 0 | 255) || out.iter().any(|o| o.index == index) {
            return None;
        }
        out.push(TintLayer { index, colour: [t[2], t[3], t[4]], strength, texture: None });
    }
    Some(out)
}

/// The masks RaceMenu's script remembers for the player's `count` layers, in the same order. The script keeps them in an array of
/// strings, which is found by its first: the skin tone's mask.
fn script_masks(body: &[u8], count: usize) -> Option<Vec<String>> {
    let at = (0..body.len().saturating_sub(14)).find(|p| {
        // The block's number and length, then its version (6) and how many strings it has.
        body[*p..*p + 4] == PAPYRUS.to_le_bytes() && body[*p + 8..*p + 10] == [6, 0] && papyrus_strings(body, *p + 10).is_some()
    })?;
    let (strings, start) = papyrus_strings(body, at + 10)?;
    let is_mask = |s: &str| s.to_ascii_lowercase().ends_with(".dds");
    let first: Vec<u32> = strings.iter().enumerate().filter(|(_, s)| is_mask(s) && s.to_ascii_lowercase().contains("skintone")).map(|(i, _)| i as u32).collect();
    if first.is_empty() {
        return None;
    }
    let value = |p: usize| (body.get(p) == Some(&PAPYRUS_STRING)).then(|| body.get(p + 1..p + 5)).flatten().map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    (start..body.len()).find_map(|p| {
        value(p).filter(|id| first.contains(id))?;
        (0..count).map(|k| strings.get(value(p + k * 5)? as usize).filter(|s| is_mask(s)).cloned()).collect()
    })
}

/// The scripts' table of strings at `p`, and where it ends.
fn papyrus_strings(body: &[u8], p: usize) -> Option<(Vec<String>, usize)> {
    let (count, mut p) = read_u32(body, p).ok()?;
    let mut out = Vec::new();
    for _ in 0..count {
        let (s, next) = read_wstring(body, p).ok()?;
        out.push(s);
        p = next;
    }
    (!out.is_empty()).then_some((out, p))
}

/// The player's RaceMenu overlays in the `.skse` file beside a save, the lowest layer first. Empty if there is no such file, or none in
/// it. `female` picks whose: RaceMenu keeps a set for each sex.
pub fn read_overlays_from_file(save: &Path, female: bool) -> Result<Vec<Overlay>> {
    let path = save.with_extension("skse");
    match std::fs::read(&path) {
        Ok(buf) => overlays(&buf, PLAYER, female).with_context(|| path.display().to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// The overlays of the reference `who` in an SKSE co-save held in memory.
pub fn overlays(buf: &[u8], who: u32, female: bool) -> Result<Vec<Overlay>> {
    ensure!(buf.starts_with(b"SKSE"), "not an SKSE co-save");
    let (plugins, mut p) = read_u32(buf, 16)?;
    let mut out = Vec::new();
    for _ in 0..plugins {
        let (signature, next) = read_bytes(buf, p, 4)?;
        let (_chunks, next) = read_u32(buf, next)?;
        let (len, next) = read_u32(buf, next)?;
        let (data, next) = read_bytes(buf, next, len as usize)?;
        p = next;
        if signature == b"EEKS" {
            out = racemenu(data, who, female)?;
        }
    }
    out.sort_by_key(|o| (o.area, o.layer));
    Ok(out)
}

/// One record of a plugin's part of the file. A record's name is stored back to front.
struct Record<'a> {
    kind: [u8; 4],
    version: u32,
    data: &'a [u8],
}

/// Reads as SKSE's own reader does: from the record it is at, which stays the current one until the next is asked for. A list's records
/// follow the record that starts it, and what comes after a list is at the end of the list's last record.
struct Records<'a> {
    list: Vec<Record<'a>>,
    at: usize,
    pos: usize,
}

impl<'a> Records<'a> {
    fn next(&mut self, kind: &[u8; 4]) -> Result<()> {
        self.at += 1;
        self.pos = 0;
        let found = self.list.get(self.at).context("the records end early")?.kind;
        ensure!(found == *kind, "expected a {} record, not {}", String::from_utf8_lossy(kind), String::from_utf8_lossy(&found));
        Ok(())
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let (bytes, next) = read_bytes(self.list[self.at].data, self.pos, len)?;
        self.pos = next;
        Ok(bytes)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        Ok(read_u16(self.take(2)?, 0)?.0)
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(read_u32(self.take(4)?, 0)?.0)
    }
}

/// RaceMenu's part of the file as records, in order.
fn records(data: &[u8]) -> Result<Vec<Record<'_>>> {
    let mut list = Vec::new();
    let mut p = 0;
    while p < data.len() {
        let (kind, next) = read_bytes(data, p, 4)?;
        let (version, next) = read_u32(data, next)?;
        let (len, next) = read_u32(data, next)?;
        let (bytes, next) = read_bytes(data, next, len as usize)?;
        list.push(Record { kind: [kind[3], kind[2], kind[1], kind[0]], version, data: bytes });
        p = next;
    }
    Ok(list)
}

/// RaceMenu's table of strings, which the other records name by number.
fn string_table(list: &[Record]) -> Result<Vec<String>> {
    let mut strings = Vec::new();
    if let Some(table) = list.iter().find(|r| r.kind == *b"STTB" && r.version >= 3) {
        let (count, mut p) = read_u32(table.data, 0)?;
        for _ in 0..count {
            let (s, next) = read_wstring(table.data, p)?;
            strings.push(s);
            p = next;
        }
    }
    Ok(strings)
}

/// One thing RaceMenu changes on a part, as it is in the file: `raw` is the whole record.
struct Value {
    key: u16,
    index: u8,
    raw: Vec<u8>,
}

/// What RaceMenu changes on one named part, such as `Body [Ovl0]`. The name is a number in the table of strings.
struct Node {
    name: u32,
    values: Vec<Value>,
}

/// What is changed on one character: for each sex (1 is female), its parts. With it, the records it takes up in the list.
struct Nodes {
    sexes: Vec<(u8, Vec<Node>)>,
    records: std::ops::Range<usize>,
}

/// The changed parts of `who`, if RaceMenu has any. Gives the records back, as the reader has to own them.
fn nodes_of<'a>(list: Vec<Record<'a>>, who: u32) -> Result<(Vec<Record<'a>>, Option<Nodes>)> {
    let starts: Vec<usize> = (0..list.len()).filter(|i| list[*i].kind == *b"NDEN").collect();
    let mut r = Records { list, at: 0, pos: 0 };
    for at in starts {
        (r.at, r.pos) = (at, 0);
        // The low half of the handle is the reference.
        let handle = r.u32()?;
        r.u32()?;
        if handle != who {
            continue;
        }
        ensure!(r.list[at].version >= 3, "RaceMenu's overlays were saved by an old version, which isn't read");
        let sexes = read_nodes(&mut r)?;
        ensure!(r.pos == r.list[r.at].data.len(), "RaceMenu's overlays have more in them than is known");
        let records = at..r.at + 1;
        return Ok((r.list, Some(Nodes { sexes, records })));
    }
    Ok((r.list, None))
}

fn read_nodes(r: &mut Records) -> Result<Vec<(u8, Vec<Node>)>> {
    let mut sexes = Vec::new();
    for _ in 0..r.u8()? {
        let sex = r.u8()?;
        let mut nodes = Vec::new();
        for _ in 0..r.u32()? {
            r.next(b"NOEN")?;
            let name = r.u32()?;
            r.next(b"OVST")?;
            let mut values = Vec::new();
            for _ in 0..r.u32()? {
                r.next(b"OVRV")?;
                let (key, kind) = (r.u16()?, r.u8()?);
                // A texture has the number of its slot, and an animation or a move the number of its part.
                let index = if key == KEY_TEXTURE || (20..=24).contains(&key) || (30..=32).contains(&key) { r.u8()? } else { 0 };
                // None, a handle, a string, a whole number, a decimal, yes or no.
                match kind {
                    0 => {}
                    1 => drop(r.take(8)?),
                    2..=4 => drop(r.take(4)?),
                    5 => drop(r.u8()?),
                    other => bail!("RaceMenu value of an unknown kind {other}"),
                }
                values.push(Value { key, index, raw: r.list[r.at].data[..r.pos].to_vec() });
            }
            nodes.push(Node { name, values });
        }
        sexes.push((sex, nodes));
    }
    Ok(sexes)
}

/// The overlay a changed part is, if it is one and it shows.
fn overlay_of(node: &Node, strings: &[String]) -> Result<Option<Overlay>> {
    let text = |id: u32| strings.get(id as usize).cloned().context("a name that isn't in RaceMenu's table");
    let name = text(node.name)?;
    let (mut texture, mut colour, mut alpha) = (String::new(), None, 1.0f32);
    for v in &node.values {
        let last = || Ok::<u32, anyhow::Error>(read_u32(&v.raw, v.raw.len().saturating_sub(4))?.0);
        match (v.key, v.raw[2]) {
            (KEY_TEXTURE, 2) if v.index == 0 => texture = text(last()?)?,
            (KEY_TINT, 3) => {
                let [_, red, green, blue] = last()?.to_be_bytes();
                colour = Some([red, green, blue]);
            }
            (KEY_ALPHA, 4) => alpha = f32::from_bits(last()?),
            _ => {}
        }
    }
    let clear = texture.is_empty() || texture.replace('\\', "/").to_ascii_lowercase().ends_with(UNUSED);
    Ok(overlay_node(&name).filter(|_| !clear && alpha > 0.0).map(|(area, layer)| Overlay { area, layer, texture, colour, alpha: alpha.min(1.0) }))
}

/// The overlays of `who` in RaceMenu's part of the file.
fn racemenu(data: &[u8], who: u32, female: bool) -> Result<Vec<Overlay>> {
    let list = records(data)?;
    let strings = string_table(&list)?;
    let mut out = Vec::new();
    for (sex, nodes) in nodes_of(list, who)?.1.into_iter().flat_map(|n| n.sexes) {
        if (sex == 1) == female {
            for node in &nodes {
                out.extend(overlay_of(node, &strings)?);
            }
        }
    }
    Ok(out)
}

/// The player's co-save `buf` with `overlays` as all the paint of that sex, and everything else byte for byte as it was: the other
/// plugins' parts, other characters, the player's other sex, and what RaceMenu keeps on a layer besides its texture, colour and strength.
/// Fails if RaceMenu has nothing in the file, as it has in every save made with it.
pub fn with_overlays(buf: &[u8], female: bool, overlays: &[Overlay]) -> Result<Vec<u8>> {
    ensure!(buf.starts_with(b"SKSE"), "not an SKSE co-save");
    let (plugins, mut p) = read_u32(buf, 16)?;
    let mut out = buf[..p].to_vec();
    let mut found = false;
    for _ in 0..plugins {
        let start = p;
        let (signature, next) = read_bytes(buf, p, 4)?;
        let (_, next) = read_u32(buf, next)?;
        let (len, next) = read_u32(buf, next)?;
        let (data, next) = read_bytes(buf, next, len as usize)?;
        p = next;
        if signature != b"EEKS" {
            out.extend(&buf[start..p]);
            continue;
        }
        found = true;
        let (count, data) = repaint(data, PLAYER, female, overlays)?;
        out.extend(signature);
        out.extend(count.to_le_bytes());
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
    }
    ensure!(found, "RaceMenu has nothing in this save: save once in the game with RaceMenu running, then paint that save");
    out.extend(&buf[p..]);
    // Read it back: a file that doesn't say what was asked for is never given out.
    let mut wanted = overlays.to_vec();
    wanted.sort_by_key(|o| (o.area, o.layer));
    ensure!(self::overlays(&out, PLAYER, female)? == wanted, "the paint didn't read back as it was written");
    Ok(out)
}

/// RaceMenu's part with other paint on `who`, and how many records it has.
fn repaint(data: &[u8], who: u32, female: bool, overlays: &[Overlay]) -> Result<(u32, Vec<u8>)> {
    let list = records(data)?;
    let table = list.iter().position(|r| r.kind == *b"STTB").context("RaceMenu's part has no table of strings")?;
    ensure!(list[table].version == 3, "RaceMenu's part is version {}, and only 3 is known", list[table].version);
    let mut strings = string_table(&list)?;
    let known = strings.len();
    let mut id_of = |text: &str| -> u32 {
        let at = strings.iter().position(|s| s == text).unwrap_or_else(|| {
            strings.push(text.to_string());
            strings.len() - 1
        });
        at as u32
    };
    let named: Vec<(u32, &Overlay)> = overlays.iter().map(|o| (id_of(&format!("{} [Ovl{}]", o.area.name(), o.layer)), o)).collect();
    let textures: Vec<u32> = overlays.iter().map(|o| id_of(&o.texture)).collect();

    let (list, nodes) = nodes_of(list, who)?;
    if let Some(n) = &nodes {
        ensure!(list[n.records.start].version == 3, "RaceMenu's overlays are version {}, and only 3 is known", list[n.records.start].version);
    }
    // Without any yet, they go where RaceMenu writes them: before the records of weapons, skins, body shapes and items.
    let after = [*b"WPEN", *b"SKNR", *b"MRPH", *b"ITEE"];
    let place = nodes.as_ref().map(|n| n.records.clone()).unwrap_or_else(|| {
        let at = list.iter().position(|r| after.contains(&r.kind)).unwrap_or(list.len());
        at..at
    });
    let mut sexes = nodes.map(|n| n.sexes).unwrap_or_default();
    let sex = u8::from(female);
    if !sexes.iter().any(|(s, _)| *s == sex) {
        sexes.push((sex, Vec::new()));
        sexes.sort_by_key(|(s, _)| *s);
    }
    let parts = &mut sexes.iter_mut().find(|(s, _)| *s == sex).context("just added")?.1;
    // Layers that showed and no longer do. One that doesn't show is left alone.
    let mut kept = Vec::new();
    for node in parts.drain(..) {
        if overlay_of(&node, &strings)?.is_none() || named.iter().any(|(name, _)| *name == node.name) {
            kept.push(node);
        }
    }
    *parts = kept;
    for ((name, o), texture) in named.iter().zip(textures) {
        let at = parts.iter().position(|n| n.name == *name).unwrap_or_else(|| {
            parts.push(Node { name: *name, values: Vec::new() });
            parts.len() - 1
        });
        let node = &mut parts[at];
        if overlay_of(node, &strings)?.as_ref() == Some(*o) {
            continue;
        }
        node.values.retain(|v| !(v.key == KEY_TINT || v.key == KEY_ALPHA || (v.key == KEY_TEXTURE && v.index == 0)));
        let mut set = |key: u16, rest: &[u8]| {
            let raw = [&key.to_le_bytes()[..], rest].concat();
            node.values.push(Value { key, index: 0, raw });
        };
        if let Some([r, g, b]) = o.colour {
            set(KEY_TINT, &[3, b, g, r, 0]);
        }
        set(KEY_ALPHA, &[&[4][..], &o.alpha.to_le_bytes()].concat());
        set(KEY_TEXTURE, &[&[2, 0][..], &texture.to_le_bytes()].concat());
        node.values.sort_by_key(|v| (v.key, v.index));
    }
    sexes.retain(|(_, parts)| !parts.is_empty());

    let mut out = Vec::with_capacity(data.len() + 1024);
    let mut count = 0;
    let mut put = |kind: &[u8; 4], version: u32, data: &[u8]| {
        out.extend(kind.iter().rev());
        out.extend(version.to_le_bytes());
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
        count += 1;
    };
    let copy = |put: &mut dyn FnMut(&[u8; 4], u32, &[u8]), range: std::ops::Range<usize>| -> Result<()> {
        for i in range {
            let r = &list[i];
            if i == table {
                let mut t = (strings.len() as u32).to_le_bytes().to_vec();
                t.extend(&r.data[4..]);
                for s in &strings[known..] {
                    ensure!(s.is_ascii() && s.len() <= usize::from(u16::MAX), "{s}: RaceMenu can't keep this name");
                    t.extend((s.len() as u16).to_le_bytes());
                    t.extend(s.as_bytes());
                }
                put(&r.kind, r.version, &t);
            } else {
                put(&r.kind, r.version, r.data);
            }
        }
        Ok(())
    };
    copy(&mut put, 0..place.start)?;
    if !sexes.is_empty() {
        write_nodes(&mut put, who, &sexes);
    }
    copy(&mut put, place.end..list.len())?;
    Ok((count, out))
}

/// Write what is changed on `who` as RaceMenu does: each list's length, and what comes after a list, go at the end of the record before.
fn write_nodes(put: &mut dyn FnMut(&[u8; 4], u32, &[u8]), who: u32, sexes: &[(u8, Vec<Node>)]) {
    let mut open = (*b"NDEN", [&u64::from(who).to_le_bytes()[..], &[sexes.len() as u8]].concat());
    let mut next = |open: &mut ([u8; 4], Vec<u8>), kind: [u8; 4], data: Vec<u8>| {
        let done = std::mem::replace(open, (kind, data));
        put(&done.0, 3, &done.1);
    };
    for (sex, nodes) in sexes {
        open.1.push(*sex);
        open.1.extend((nodes.len() as u32).to_le_bytes());
        for node in nodes {
            next(&mut open, *b"NOEN", node.name.to_le_bytes().to_vec());
            next(&mut open, *b"OVST", (node.values.len() as u32).to_le_bytes().to_vec());
            for v in &node.values {
                next(&mut open, *b"OVRV", v.raw.clone());
            }
        }
    }
    put(&open.0, 3, &open.1);
}

/// Save a copy of `save` with `overlays` as the player's paint: a new save beside it, numbered as the game's next one would be (see
/// [`crate::saves::write_copy`]). The save it is made from isn't touched. Gives the new save's path.
pub fn save_painted_copy(save: &Path, female: bool, overlays: &[Overlay]) -> Result<std::path::PathBuf> {
    let path = save.with_extension("skse");
    let cosave = match std::fs::read(&path) {
        Ok(buf) => buf,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!("this save has no .skse file: save once in the game with RaceMenu running, then paint that save"),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let painted = with_overlays(&cosave, female, overlays).with_context(|| path.display().to_string())?;
    crate::saves::write_copy(save, &painted)
}

/// The area and layer in a name like `Body [Ovl0]`. RaceMenu's overlays for magic effects (`[SOvl0]`) aren't paint.
fn overlay_node(name: &str) -> Option<(Area, u32)> {
    let (area, layer) = name.split_once(" [Ovl")?;
    let area = match area {
        "Body" => Area::Body,
        "Hands" => Area::Hands,
        "Feet" => Area::Feet,
        "Face" => Area::Face,
        _ => return None,
    };
    Some((area, layer.strip_suffix(']')?.parse().ok()?))
}

/// An overlay with its texture read.
#[derive(Debug, Clone)]
pub struct Layer {
    pub texture: std::sync::Arc<Texture>,
    pub colour: Option<[u8; 3]>,
    pub alpha: f32,
}

/// Read the textures of `overlays`, reporting each in `textures`; one that can't be read is left out, as it is clear in the game.
pub fn load_layers<'a>(resolver: &AssetResolver, overlays: impl IntoIterator<Item = &'a Overlay>, max_side: usize, textures: &mut Vec<TextureStatus>) -> Vec<Layer> {
    let read = overlays.into_iter().filter_map(|o| {
        let (texture, status) = load_texture(resolver, &format!("{:?} paint {}", o.area, o.layer + 1), &o.texture, max_side);
        textures.push(status);
        Some(Layer { texture: texture?, colour: o.colour, alpha: o.alpha })
    });
    read.collect()
}

/// The colours that tint the face: the skin tone with each mask's colour mixed in where the mask is bright. Measured on the game's own
/// finished face textures: the median difference is under 2 of 255. `None` if no mask can be read; each is reported in `textures`.
pub fn face_tone(resolver: &AssetResolver, skin: [u8; 3], masks: &[TintMask], max_side: usize, textures: &mut Vec<TextureStatus>) -> Option<Texture> {
    let read = masks.iter().filter_map(|m| {
        let (texture, status) = load_texture(resolver, "Face paint", &m.path, max_side);
        textures.push(status);
        Some((texture?, m))
    });
    let read: Vec<_> = read.collect();
    let width = read.iter().map(|(t, _)| t.width).max()?;
    let height = read.iter().map(|(t, _)| t.height).max()?;
    let mut tone = Texture { width, height, pixels: [skin[0], skin[1], skin[2], 255].repeat(width * height) };
    for (mask, m) in read {
        let colour = if m.skin { skin } else { m.colour };
        tone.change(|at, [r, g, b, a]| {
            let k = mask.sample_at(at)[0] / 255.0 * m.strength;
            let mix = |c: f32, i: usize| c + (f32::from(colour[i]) - c) * k;
            [mix(r, 0), mix(g, 1), mix(b, 2), a]
        });
    }
    Some(tone)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tint(index: u16, colour: [u8; 3], strength: f32) -> Vec<u8> {
        let mut b = index.to_le_bytes().to_vec();
        b.extend(colour);
        b.push(0);
        b.extend(strength.to_le_bytes());
        b
    }

    #[test]
    fn the_paint_list_is_found_by_its_shape_and_the_skin_tone_in_it() {
        let skin = [0x9b, 0x8b, 0x84];
        // Bytes as they stand before the list in a real save, then three layers and what follows.
        let mut b = vec![0x41, 0x37, 0x46, 1, 0, 0, 0, 3, 0, 0, 0];
        b.extend(tint(16, skin, 1.0));
        b.extend(tint(23, [169, 84, 82], 0.376));
        b.extend(tint(52, [39, 71, 37], 0.0));
        b.extend([0, 0, 0, 0, 0x45, 0x16, 0x47]);
        let found = find_tints(&b, skin).expect("a list");
        assert_eq!(found.iter().map(|t| (t.index, t.strength)).collect::<Vec<_>>(), [(16, 1.0), (23, 0.376), (52, 0.0)]);
        assert_eq!(found[1].colour, [169, 84, 82]);
        assert_eq!(find_tints(&b, [1, 2, 3]), None, "another character's tone");
        assert_eq!(find_tints(&b[..30], skin), None, "cut short");
        // Other data that reads as one layer, but only 4e-37 strong.
        let stray = [1, 0, 0, 0, 1, 0, 0, 0, 3, 0, 0, 0, 0, 3];
        assert_eq!(find_tints(&stray, [0, 0, 3]), None);
    }

    #[test]
    fn racemenus_script_names_the_masks_in_the_order_of_the_layers() {
        let strings = ["", "x", "TintMasks\\SkinTone.dds", "Mod\\Stripe.dds"];
        let mut b = vec![9, 9, 9];
        b.extend(PAPYRUS.to_le_bytes());
        b.extend([0; 4]);
        b.extend([6, 0]);
        b.extend((strings.len() as u32).to_le_bytes());
        for s in strings {
            b.extend((s.len() as u16).to_le_bytes());
            b.extend(s.as_bytes());
        }
        b.extend([7, 7]);
        for id in [2u32, 3, 0] {
            b.push(PAPYRUS_STRING);
            b.extend(id.to_le_bytes());
        }
        assert_eq!(script_masks(&b, 2).unwrap(), ["TintMasks\\SkinTone.dds", "Mod\\Stripe.dds"]);
        assert_eq!(script_masks(&b, 3), None, "the third isn't a texture, so the list isn't of three layers");
    }

    /// A co-save with RaceMenu's part holding these records.
    fn cosave(records: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut part = Vec::new();
        for (kind, data) in records {
            part.extend(kind.iter().rev());
            part.extend(3u32.to_le_bytes());
            part.extend((data.len() as u32).to_le_bytes());
            part.extend(data);
        }
        let mut b = b"SKSE".to_vec();
        for n in [1u32, 0, 0, 1] {
            b.extend(n.to_le_bytes());
        }
        b.extend(b"EEKS");
        b.extend((records.len() as u32).to_le_bytes());
        b.extend((part.len() as u32).to_le_bytes());
        b.extend(part);
        b
    }

    fn strings(list: &[&str]) -> Vec<u8> {
        let mut b = (list.len() as u32).to_le_bytes().to_vec();
        for s in list {
            b.extend((s.len() as u16).to_le_bytes());
            b.extend(s.as_bytes());
        }
        b
    }

    #[test]
    fn overlays_are_read_for_the_character_and_the_sex_asked_for() {
        let id = |n: u32| n.to_le_bytes().to_vec();
        let texture = |s: u32| [vec![9, 0, 2, 0], id(s)].concat();
        let colour = vec![7, 0, 3, 0x69, 0x14, 0x3e, 0x00];
        let alpha = [vec![8, 0, 4], 0.5f32.to_le_bytes().to_vec()].concat();
        let names = strings(&["Body [Ovl1]", "Body [Ovl0]", "Hands [Ovl0]", "Body [SOvl0]", "a\\body.dds", "Actors\\Character\\Overlays\\Default.dds", "b.dds"]);
        // Two sexes: the woman's list starts at the end of the last record of the man's.
        let start = |who: u32| [id(who), id(0), vec![2, 0], id(1)].concat();
        let mut records = vec![(b"STTB", names)];
        records.extend([(b"NDEN", start(0x99)), (b"NOEN", id(1)), (b"OVST", id(1)), (b"OVRV", [texture(6), vec![1], id(0)].concat())]);
        records.extend([(b"NDEN", start(0x14)), (b"NOEN", id(1)), (b"OVST", id(1)), (b"OVRV", [texture(6), vec![1], id(4)].concat())]);
        records.extend([(b"NOEN", id(0)), (b"OVST", id(3)), (b"OVRV", colour), (b"OVRV", alpha), (b"OVRV", texture(4))]);
        records.extend([(b"NOEN", id(1)), (b"OVST", id(1)), (b"OVRV", texture(6))]);
        records.extend([(b"NOEN", id(2)), (b"OVST", id(1)), (b"OVRV", texture(5))]);
        records.extend([(b"NOEN", id(3)), (b"OVST", id(1)), (b"OVRV", texture(4))]);
        let b = cosave(&records);
        let body = |layer, texture: &str, colour, alpha| Overlay { area: Area::Body, layer, texture: texture.into(), colour, alpha };
        let woman = [body(0, "b.dds", None, 1.0), body(1, "a\\body.dds", Some([0x3e, 0x14, 0x69]), 0.5)];
        assert_eq!(overlays(&b, 0x14, true).unwrap(), woman, "in order; the unused and the magic ones are left out");
        assert_eq!(overlays(&b, 0x14, false).unwrap(), [body(0, "b.dds", None, 1.0)]);
        assert_eq!(overlays(&b, 0x15, true).unwrap(), []);
        assert!(overlays(b"nonsense", 0x14, true).is_err());
        assert!(overlays(&b[..b.len() - 3], 0x14, true).is_err(), "cut short is an error, not a crash");
    }

    /// A co-save with another plugin before RaceMenu's part and one after.
    fn between_others(records: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let other = |name: &[u8; 4]| [&name[..], &[0, 0, 0, 0, 3, 0, 0, 0, 7, 8, 9]].concat();
        let mut b = cosave(records);
        let mine = b.split_off(20);
        b[16] = 3;
        [b, other(b"AAAA"), mine, other(b"ZZZZ")].concat()
    }

    fn paint(area: Area, layer: u32, texture: &str, colour: Option<[u8; 3]>, alpha: f32) -> Overlay {
        Overlay { area, layer, texture: texture.into(), colour, alpha }
    }

    #[test]
    fn a_character_with_no_paint_gets_some_and_taking_it_off_leaves_the_records_as_they_were() {
        let id = |n: u32| n.to_le_bytes().to_vec();
        let b = between_others(&[(b"STTB", strings(&["x"])), (b"AOVL", vec![1; 8]), (b"MRPH", id(5)), (b"ITEE", id(6))]);
        let wanted = [paint(Area::Body, 0, "a\\b.dds", Some([1, 2, 3]), 0.5), paint(Area::Face, 2, "c.dds", None, 1.0)];
        let painted = with_overlays(&b, true, &wanted).unwrap();
        assert_eq!(overlays(&painted, PLAYER, true).unwrap(), wanted);
        assert_eq!(overlays(&painted, PLAYER, false).unwrap(), []);
        assert!(painted.starts_with(&b[..16]) && painted.ends_with(&b[b.len() - 15..]), "the other plugins' parts are the same");
        let kinds = |buf: &[u8]| {
            let at = buf.windows(4).position(|w| w == b"EEKS").unwrap();
            let len = read_u32(buf, at + 8).unwrap().0 as usize;
            let list = records(&buf[at + 12..at + 12 + len]).unwrap();
            assert_eq!(read_u32(buf, at + 4).unwrap().0 as usize, list.len(), "the count of records is right");
            list.iter().map(|r| (String::from_utf8(r.kind.to_vec()).unwrap(), r.data.to_vec())).collect::<Vec<_>>()
        };
        let order: Vec<String> = kinds(&painted).into_iter().map(|k| k.0).collect();
        assert_eq!(order[..4], ["STTB", "AOVL", "NDEN", "NOEN"]);
        assert_eq!(order[order.len() - 2..], ["MRPH", "ITEE"]);
        let clean = with_overlays(&painted, true, &[]).unwrap();
        assert_eq!(kinds(&clean)[1..], kinds(&b)[1..], "only the table of strings has grown");
    }

    #[test]
    fn painting_keeps_what_it_is_not_asked_to_change() {
        let id = |n: u32| n.to_le_bytes().to_vec();
        let texture = |s: u32| [vec![9, 0, 2, 0], id(s)].concat();
        let start = |who: u32, sexes: u8, sex: u8| [id(who), id(0), vec![sexes, sex], id(1)].concat();
        let names = strings(&["Body [Ovl0]", "a.dds", "Body [Ovl1]", "Body [SOvl0]"]);
        let glow = vec![1, 0, 4, 0, 0, 0x80, 0x3f];
        let mut list = vec![(b"STTB", names), (b"NDEN", start(0x99, 1, 1)), (b"NOEN", id(0)), (b"OVST", id(1)), (b"OVRV", texture(1))];
        // The player as a man, then as a woman: a layer that glows, one with no strength, and a magic one.
        list.extend([(b"NDEN", start(PLAYER, 2, 0)), (b"NOEN", id(0)), (b"OVST", id(1)), (b"OVRV", [texture(1), vec![1], id(3)].concat())]);
        list.extend([(b"NOEN", id(0)), (b"OVST", id(2)), (b"OVRV", glow.clone()), (b"OVRV", texture(1))]);
        list.extend([(b"NOEN", id(2)), (b"OVST", id(2)), (b"OVRV", vec![8, 0, 4, 0, 0, 0, 0]), (b"OVRV", texture(1))]);
        list.extend([(b"NOEN", id(3)), (b"OVST", id(1)), (b"OVRV", texture(1)), (b"MRPH", id(5))]);
        let b = between_others(&list);
        let now = overlays(&b, PLAYER, true).unwrap();
        assert_eq!(now, [paint(Area::Body, 0, "a.dds", None, 1.0)]);
        assert_eq!(with_overlays(&b, true, &now).unwrap(), b, "asking for what is there changes no byte");

        let new = [paint(Area::Body, 0, "b.dds", Some([9, 8, 7]), 0.25)];
        let painted = with_overlays(&b, true, &new).unwrap();
        assert_eq!(overlays(&painted, PLAYER, true).unwrap(), new);
        assert_eq!(overlays(&painted, PLAYER, false).unwrap(), now, "the other sex");
        assert_eq!(overlays(&painted, 0x99, true).unwrap(), now, "another character");
        assert!(painted.windows(glow.len()).any(|w| w == glow), "the layer still glows");
        assert_eq!(with_overlays(&painted, true, &now).unwrap().len(), b.len() + "b.dds".len() + 2 + 12 + 7, "back again: a string more, and the strength is written");
    }

    #[test]
    fn a_co_save_racemenu_is_not_in_is_refused() {
        let mut b = cosave(&[(b"STTB", strings(&["x"]))]);
        b[20] = b'X';
        assert!(format!("{:#}", with_overlays(&b, true, &[]).unwrap_err()).contains("save once in the game"));
    }

    #[test]
    fn the_layers_are_as_many_as_racemenus_settings_say() {
        let ini = "[Overlays]\nbPlayerOnly=1\n[Overlays/Body] ; \"Body [Ovl#]\"\niNumOverlays=6 ; Default[6]\niSpellOverlays=1\n[Overlays/Face]\r\niNumOverlays = 2\r\n[Other]\niNumOverlays=9";
        assert_eq!(layer_counts(ini), [6, 3, 3, 2]);
    }

    #[test]
    fn a_save_with_no_co_save_has_no_overlays() {
        assert_eq!(read_overlays_from_file(Path::new("/nowhere/at-all.ess"), true).unwrap(), []);
    }

    #[test]
    fn a_mask_colours_the_face_where_it_is_bright_as_strongly_as_it_says() {
        let dir = crate::bsa::tests::temp_dir("paint_face_tone");
        std::fs::create_dir_all(dir.join("textures/masks")).unwrap();
        std::fs::write(dir.join("textures/masks/all.dds"), crate::dds::tests::make_bgra(4, 4, [255, 255, 255, 255])).unwrap();
        std::fs::write(dir.join("textures/masks/none.dds"), crate::dds::tests::make_bgra(8, 8, [0, 0, 0, 255])).unwrap();
        let resolver = AssetResolver::new(&dir, []);
        let mask = |path: &str, strength| TintMask { path: path.into(), colour: [200, 0, 100], strength, skin: false };
        let mut textures = Vec::new();
        let masks = [mask("masks\\all.dds", 0.5), mask("masks\\none.dds", 1.0), mask("masks\\gone.dds", 1.0)];
        let tone = face_tone(&resolver, [100, 100, 100], &masks, 256, &mut textures).unwrap();
        assert_eq!((tone.width, &tone.pixels[..4]), (8, &[150, 50, 100, 255][..]));
        assert_eq!(textures.len(), 3, "each mask is reported, the missing one too");
        let own = TintMask { skin: true, ..mask("masks\\all.dds", 1.0) };
        assert_eq!(face_tone(&resolver, [9, 8, 7], &[own], 256, &mut textures).unwrap().pixels[..4], [9, 8, 7, 255], "the skin tone's own layer follows the tone");
        assert!(face_tone(&resolver, [1, 2, 3], &[mask("masks\\gone.dds", 1.0)], 256, &mut textures).is_none());
    }
}
