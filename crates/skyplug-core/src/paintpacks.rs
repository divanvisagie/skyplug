//! The body paint designs the installed mods offer in RaceMenu.
//!
//! A paint pack has no list a tool could read: its script (a `.pex`, compiled Papyrus) calls RaceMenu's `AddBodyPaint("name",
//! "texture")` and the like when the race menu opens. So the scripts are read, and those calls taken out of them. The layout of a
//! `.pex` is as the Papyrus tools have it (Champollion, Caprica): big-endian, a table of strings, then the objects with their functions
//! as instructions.

use anyhow::{Context, Result, ensure};

use crate::assets::{AssetResolver, Source, normalize};
use crate::paint::Area;

const MAGIC: [u8; 4] = [0xFA, 0x57, 0xC0, 0xDE];
/// RaceMenu's functions that offer a design, and what it goes on. (`AddWarpaint` is for the game's own face paint, which isn't an
/// overlay.)
const CALLS: [(&str, Area); 4] = [("addbodypaint", Area::Body), ("addhandpaint", Area::Hands), ("addfeetpaint", Area::Feet), ("addfacepaint", Area::Face)];
/// How many arguments each instruction has, by its number. The three calls have a list of more after them.
const ARGUMENTS: [u8; 36] = [0, 3, 3, 3, 3, 3, 3, 3, 3, 3, 2, 2, 2, 2, 2, 3, 3, 3, 3, 3, 1, 2, 2, 3, 2, 3, 1, 3, 3, 3, 2, 2, 3, 3, 4, 4];
const CALL_METHOD: u8 = 23;
const CALL_PARENT: u8 = 24;
const CALL_STATIC: u8 = 25;

/// One design a pack offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Design {
    pub area: Area,
    pub name: String,
    pub texture: String,
    /// The script that offers it, without `.pex`.
    pub script: String,
    /// Whether the game has the texture; a pack can list one it doesn't ship.
    pub found: bool,
}

/// Every design the scripts in the load order offer, in the order of the scripts' names and then the script's own. The game's own
/// archives (`Skyrim - Misc.bsa` and so on) have none and aren't looked in. A script that can't be read is left out.
pub fn designs(resolver: &AssetResolver) -> Vec<Design> {
    let mut scripts: Vec<String> = Vec::new();
    for folder in std::fs::read_dir(resolver.data_dir()).into_iter().flatten().flatten().filter(|e| e.file_name().eq_ignore_ascii_case("scripts")) {
        let files = std::fs::read_dir(folder.path()).into_iter().flatten().flatten();
        scripts.extend(files.map(|f| normalize(&format!("scripts/{}", f.file_name().to_string_lossy()))));
    }
    for archive in resolver.archives() {
        let name = archive.path().file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        if !name.starts_with("skyrim - ") {
            scripts.extend(archive.entries().iter().map(|e| normalize(&e.path)).filter(|p| p.starts_with("scripts\\")));
        }
    }
    scripts.retain(|p| p.ends_with(".pex"));
    scripts.sort();
    scripts.dedup();
    let mut out: Vec<Design> = Vec::new();
    for path in scripts {
        let Some(found) = resolver.resolve(&path) else { continue };
        let Ok(bytes) = read(resolver, &found.winner) else { continue };
        if !has_calls(&bytes) {
            continue;
        }
        let script = path.trim_start_matches("scripts\\").trim_end_matches(".pex");
        for (area, name, texture) in offered(&bytes).unwrap_or_default() {
            let found = resolver.resolve(&texture).or_else(|| resolver.resolve(&format!("textures\\{texture}"))).is_some();
            let design = Design { area, name, texture, script: script.to_string(), found };
            if !out.contains(&design) {
                out.push(design);
            }
        }
    }
    out
}

fn read(resolver: &AssetResolver, source: &Source) -> Result<Vec<u8>> {
    resolver.read(source)
}

/// Whether a script names any of the functions: most don't, and needn't be taken apart.
fn has_calls(bytes: &[u8]) -> bool {
    bytes.windows(5).enumerate().any(|(i, w)| {
        w.eq_ignore_ascii_case(b"paint") && CALLS.iter().any(|(name, _)| (i + 5).checked_sub(name.len()).is_some_and(|s| bytes[s..i + 5].eq_ignore_ascii_case(name.as_bytes())))
    })
}

/// The designs one script offers with a name and a texture written in the call.
fn offered(bytes: &[u8]) -> Result<Vec<(Area, String, String)>> {
    let mut p = Pex { bytes, at: 0, strings: Vec::new() };
    ensure!(p.take(4)? == MAGIC, "not a compiled script");
    p.take(2 + 2 + 8)?; // versions, the game, when it was compiled
    for _ in 0..3 {
        p.text()?; // the source, who compiled it and where
    }
    for _ in 0..p.u16()? {
        let s = p.text()?;
        p.strings.push(s);
    }
    if p.u8()? != 0 {
        p.take(8)?;
        for _ in 0..p.u16()? {
            p.take(7)?;
            let lines = p.u16()?;
            p.take(usize::from(lines) * 2)?;
        }
    }
    let flags = p.u16()?;
    p.take(usize::from(flags) * 3)?;
    let mut out = Vec::new();
    for _ in 0..p.u16()? {
        p.take(2 + 4 + 2 + 2 + 4 + 2)?; // name, size, parent, documentation, flags, the first state
        for _ in 0..p.u16()? {
            p.take(2 + 2 + 4)?;
            p.value()?;
        }
        for _ in 0..p.u16()? {
            p.take(2 + 2 + 2 + 4)?;
            let kind = p.u8()?;
            if kind & 4 != 0 {
                p.take(2)?;
            } else {
                for _ in 0..(kind & 1) + (kind >> 1 & 1) {
                    p.function(&mut out)?;
                }
            }
        }
        for _ in 0..p.u16()? {
            p.take(2)?;
            for _ in 0..p.u16()? {
                p.take(2)?;
                p.function(&mut out)?;
            }
        }
    }
    Ok(out)
}

struct Pex<'a> {
    bytes: &'a [u8],
    at: usize,
    strings: Vec<String>,
}

/// A value in a script: only text matters here.
enum Value {
    /// The name of a variable or function.
    Name(String),
    Text(String),
    Other,
    Count(i32),
}

impl<'a> Pex<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let bytes = self.bytes.get(self.at..self.at + len).context("the script ends early")?;
        self.at += len;
        Ok(bytes)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into()?))
    }

    fn text(&mut self) -> Result<String> {
        let len = self.u16()?;
        Ok(String::from_utf8_lossy(self.take(usize::from(len))?).into_owned())
    }

    fn named(&mut self) -> Result<String> {
        let i = self.u16()?;
        self.strings.get(usize::from(i)).cloned().context("a string that isn't in the script's table")
    }

    fn value(&mut self) -> Result<Value> {
        Ok(match self.u8()? {
            0 => Value::Other,
            1 => Value::Name(self.named()?),
            2 => Value::Text(self.named()?),
            3 => Value::Count(i32::from_be_bytes(self.take(4)?.try_into()?)),
            4 => {
                self.take(4)?;
                Value::Other
            }
            5 => {
                self.take(1)?;
                Value::Other
            }
            other => anyhow::bail!("a value of an unknown kind {other}"),
        })
    }

    /// Read past a function, taking the designs it offers.
    fn function(&mut self, out: &mut Vec<(Area, String, String)>) -> Result<()> {
        self.take(2 + 2 + 4 + 1)?; // what it gives back, documentation, flags
        for _ in 0..2 {
            let variables = self.u16()?;
            self.take(usize::from(variables) * 4)?;
        }
        for _ in 0..self.u16()? {
            let op = self.u8()?;
            let count = *ARGUMENTS.get(usize::from(op)).with_context(|| format!("an unknown instruction {op}"))?;
            let mut args = (0..count).map(|_| self.value()).collect::<Result<Vec<_>>>()?;
            if matches!(op, CALL_METHOD | CALL_PARENT | CALL_STATIC) {
                let Value::Count(more) = self.value()? else { anyhow::bail!("a call without a count of arguments") };
                args.extend((0..more).map(|_| self.value()).collect::<Result<Vec<_>>>()?);
            }
            // The function's name is first, but for a static call, whose first is the script's.
            let Some(Value::Name(called)) = args.get(usize::from(op == CALL_STATIC)).filter(|_| matches!(op, CALL_METHOD | CALL_PARENT | CALL_STATIC)) else { continue };
            let Some((_, area)) = CALLS.iter().find(|(name, _)| called.eq_ignore_ascii_case(name)) else { continue };
            if let Some([Value::Text(name), Value::Text(texture), ..]) = args.get(usize::from(count)..) {
                if !texture.is_empty() {
                    out.push((*area, name.clone(), texture.clone()));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A script with one function that makes these calls: the function called, a name and a texture.
    fn script(calls: &[(&str, &str, &str)]) -> Vec<u8> {
        let mut names: Vec<&str> = vec!["self", "::nonevar"];
        names.extend(calls.iter().flat_map(|c| [c.0, c.1, c.2]));
        let text = |s: &str| [&(s.len() as u16).to_be_bytes()[..], s.as_bytes()].concat();
        let mut b = MAGIC.to_vec();
        b.extend([3, 2, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
        b.extend([text("a.psc"), text("me"), text("pc")].concat());
        b.extend((names.len() as u16).to_be_bytes());
        names.iter().for_each(|n| b.extend(text(n)));
        b.push(0); // no line numbers
        b.extend([0, 0, 0, 1]); // no flags, one object
        b.extend([0; 16]);
        b.extend([0, 0, 0, 0, 0, 1]); // no variables or properties, one state
        b.extend([0, 0, 0, 1, 0, 0]); // its name, one function, its name
        b.extend([0; 9]);
        b.extend([0, 0, 0, 0]);
        b.extend((calls.len() as u16 + 1).to_be_bytes());
        for i in 0..calls.len() as u16 {
            let id = |kind: u8, n: u16| [&[kind][..], &n.to_be_bytes()].concat();
            b.push(CALL_METHOD);
            b.extend([id(1, 2 + i * 3), id(1, 0), id(1, 1), vec![3, 0, 0, 0, 2], id(2, 3 + i * 3), id(2, 4 + i * 3)].concat());
        }
        b.extend([26, 0]); // return nothing
        b
    }

    #[test]
    fn the_designs_are_the_calls_a_script_makes() {
        let b = script(&[("AddBodyPaint", "Stripes", "a\\stripes.dds"), ("AddWarpaint", "War", "w.dds"), ("AddFeetPaint", "Toes", "a\\toes.dds"), ("Else", "x", "y")]);
        assert!(has_calls(&b));
        assert_eq!(offered(&b).unwrap(), [(Area::Body, "Stripes".into(), "a\\stripes.dds".into()), (Area::Feet, "Toes".into(), "a\\toes.dds".into())]);
        assert!(offered(&b[..b.len() - 5]).is_err(), "cut short is an error, not a crash");
        assert!(!has_calls(&script(&[("AddWarpaint", "War", "w.dds")])));
    }

    #[test]
    fn the_packs_in_an_install_are_found_with_what_they_lack() {
        let dir = crate::bsa::tests::temp_dir("paint_packs");
        std::fs::create_dir_all(dir.join("Scripts")).unwrap();
        std::fs::create_dir_all(dir.join("textures/a")).unwrap();
        std::fs::write(dir.join("textures/a/stripes.dds"), b"x").unwrap();
        std::fs::write(dir.join("Scripts/Pack.pex"), script(&[("AddBodyPaint", "Stripes", "a\\stripes.dds"), ("AddHandPaint", "Gone", "a\\gone.dds")])).unwrap();
        std::fs::write(dir.join("Scripts/Bad.pex"), b"addbodypaint").unwrap();
        let found = designs(&AssetResolver::new(&dir, []));
        assert_eq!(found.iter().map(|d| (d.name.as_str(), d.script.as_str(), d.found)).collect::<Vec<_>>(), [("Stripes", "pack", true), ("Gone", "pack", false)]);
    }
}
